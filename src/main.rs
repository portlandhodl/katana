mod engine;
mod gcode;
mod profiles;

use axum::{
    body::Bytes,
    extract::{DefaultBodyLimit, Path, Query, Request, State},
    http::{header, HeaderMap, StatusCode},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use engine::{Engine, Settings, PLATES, PRINTER};
use profiles::compatible;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::sync::Semaphore;

const MAX_UPLOAD: usize = 200 * 1024 * 1024;

#[derive(Clone, Serialize)]
#[serde(tag = "state", rename_all = "lowercase")]
enum Job {
    Slicing,
    Failed { error: String },
    Done { summary: gcode::Summary },
}

struct App {
    /// The reason is kept so the page can show it.
    engine: Result<Engine, String>,
    data: PathBuf,
    jobs: Mutex<HashMap<String, Job>>,
    one_at_a_time: Semaphore,
}
type Shared = Arc<App>;

fn fail(code: StatusCode, msg: impl Into<String>) -> Response {
    (code, Json(json!({ "error": msg.into() }))).into_response()
}

/// Binding to loopback isn't enough: other websites open in the browser can still
/// post here. Accept only our own Host, and our own Origin when one is sent.
async fn local_only(headers: HeaderMap, req: Request, next: Next) -> Response {
    let host = headers.get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or("");
    let name = host.rsplit_once(':').map_or(host, |(n, _)| n);
    let origin_ok = headers.get(header::ORIGIN).is_none_or(|o| o.as_bytes() == format!("http://{host}").as_bytes());
    if !matches!(name, "127.0.0.1" | "localhost") || !origin_ok {
        return fail(StatusCode::FORBIDDEN, "Local requests only");
    }
    next.run(req).await
}

async fn options(State(app): State<Shared>) -> Response {
    match &app.engine {
        Ok(e) => Json(json!({
            "printer": PRINTER,
            "plate": PLATES,
            "process": compatible(&e.profiles.process, PRINTER),
            "filament": compatible(&e.profiles.filament, PRINTER),
        }))
        .into_response(),
        Err(e) => fail(StatusCode::SERVICE_UNAVAILABLE, e),
    }
}

#[derive(Deserialize)]
struct NewJob {
    ext: String,
    #[serde(flatten)]
    raw: HashMap<String, String>,
}

async fn create(State(app): State<Shared>, Query(q): Query<NewJob>, body: Bytes) -> Response {
    if let Err(e) = &app.engine {
        return fail(StatusCode::SERVICE_UNAVAILABLE, e);
    }
    let ext = match q.ext.to_lowercase().as_str() {
        "stl" if body.len() > 84 || body.starts_with(b"solid") => "stl",
        "3mf" if body.starts_with(b"PK") => "3mf",
        "stl" | "3mf" => return fail(StatusCode::BAD_REQUEST, "That file doesn't look like a valid model"),
        _ => return fail(StatusCode::BAD_REQUEST, "Use an STL or 3MF file"),
    };
    let field = |k: &str| q.raw.get(k).cloned().unwrap_or_default();
    let Some(infill) = field("infill").parse().ok().filter(|v| *v <= 100) else {
        return fail(StatusCode::BAD_REQUEST, "Infill must be 0-100");
    };
    let settings = Settings {
        process: field("process"),
        filament: field("filament"),
        plate: field("plate"),
        infill,
        supports: field("supports") == "true",
    };

    let id = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos().to_string();
    let dir = app.data.join(&id);
    let model = dir.join(format!("model.{ext}"));
    let saved = async {
        tokio::fs::create_dir_all(&dir).await?;
        tokio::fs::write(&model, &body).await
    };
    if let Err(e) = saved.await {
        return fail(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    app.jobs.lock().unwrap().insert(id.clone(), Job::Slicing);

    let (app2, id2) = (app.clone(), id.clone());
    tokio::spawn(async move {
        let _permit = app2.one_at_a_time.acquire().await;
        let Ok(engine) = &app2.engine else { return };
        let result = match engine.slice(&dir, &model, &settings).await {
            Ok(sliced) => {
                let (mut summary, layers) = gcode::parse(&sliced.gcode);
                summary.warnings = sliced.warnings;
                serde_json::to_vec(&layers)
                    .map_err(|e| e.to_string())
                    .and_then(|v| std::fs::write(dir.join("layers.json"), v).map_err(|e| e.to_string()))
                    .map(|_| summary)
            }
            Err(e) => Err(e),
        };
        let job = match result {
            Ok(s) if s.layers > 0 => Job::Done { summary: s },
            Ok(_) => Job::Failed { error: "The sliced file has no printable layers".into() },
            Err(error) => Job::Failed { error },
        };
        app2.jobs.lock().unwrap().insert(id2, job);
    });
    (StatusCode::ACCEPTED, Json(json!({ "id": id }))).into_response()
}

async fn status(State(app): State<Shared>, Path(id): Path<String>) -> Response {
    match app.jobs.lock().unwrap().get(&id) {
        Some(j) => Json(j.clone()).into_response(),
        None => fail(StatusCode::NOT_FOUND, "No such job"),
    }
}

/// Only finished jobs in the map are served, so `id` can't escape the data folder.
async fn serve(app: &App, id: &str, file: &str, mime: &'static str) -> Response {
    if !matches!(app.jobs.lock().unwrap().get(id), Some(Job::Done { .. })) {
        return fail(StatusCode::NOT_FOUND, "No finished job with that id");
    }
    match tokio::fs::read(app.data.join(id).join(file)).await {
        Ok(b) => ([(header::CONTENT_TYPE, mime)], b).into_response(),
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}
async fn layers(State(app): State<Shared>, Path(id): Path<String>) -> Response {
    serve(&app, &id, "layers.json", "application/json").await
}
async fn download(State(app): State<Shared>, Path(id): Path<String>) -> Response {
    serve(&app, &id, "out.gcode.3mf", "application/octet-stream").await
}

#[tokio::main(worker_threads = 2)]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let path = |key: &str, default: &str| std::env::var_os(key).map_or(root.join(default), PathBuf::from);
    let app = Arc::new(App {
        engine: Engine::open(&path("ENGINE_DIR", "engine")),
        data: path("DATA_DIR", "data"),
        jobs: Default::default(),
        one_at_a_time: Semaphore::new(1),
    });
    let router = Router::new()
        .route("/", get(|| async { Html(include_str!("index.html")) }))
        .route("/api/options", get(options))
        .route("/api/jobs", post(create))
        .route("/api/jobs/{id}", get(status))
        .route("/api/jobs/{id}/layers", get(layers))
        .route("/api/jobs/{id}/download", get(download))
        .layer(DefaultBodyLimit::max(MAX_UPLOAD))
        .layer(middleware::from_fn(local_only))
        .with_state(app);
    let port: u16 = std::env::var("PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(8088);
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await?;
    println!("Open http://127.0.0.1:{port}");
    axum::serve(listener, router).await?;
    Ok(())
}
