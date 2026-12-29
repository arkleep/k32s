use std::net::Ipv4Addr;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path as Param, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use proto::NodeStatus;
use serde::Deserialize;

use crate::api::Workload;
use crate::cluster::Cluster;

const LARGEST_IMAGE: usize = 4 * 1024 * 1024;

#[cfg_attr(target_os = "macos", path = "bonjour.rs")]
#[cfg_attr(not(target_os = "macos"), path = "multicast.rs")]
mod discovery;

type Shared = Arc<Mutex<Cluster>>;
type Answer = Result<Response, Failure>;

pub struct Failure(StatusCode, String);
impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        (self.0, self.1).into_response()
    }
}
impl From<anyhow::Error> for Failure {
    fn from(e: anyhow::Error) -> Self {
        let database = e.chain().any(|c| c.is::<rusqlite::Error>());
        Failure(if database { StatusCode::INTERNAL_SERVER_ERROR } else { StatusCode::BAD_REQUEST }, format!("{e:#}"))
    }
}
fn missing(what: &str) -> Failure {
    Failure(StatusCode::NOT_FOUND, format!("{what} not found"))
}

pub fn router(cluster: Shared) -> Router {
    Router::new()
        .route("/v1/poll", post(poll))
        .route("/v1/images", post(put_image))
        .route("/v1/images/{digest}", get(image))
        .route("/v1/workloads", get(workloads).post(apply))
        .route("/v1/workloads/{name}", delete(remove))
        .route("/v1/nodes", get(nodes))
        .route("/v1/nodes/{id}", delete(forget))
        .route("/v1/logs/{workload}/{index}", get(logs))
        .layer(DefaultBodyLimit::max(LARGEST_IMAGE))
        .with_state(cluster)
}

async fn poll(State(c): State<Shared>, Json(status): Json<NodeStatus>) -> Answer {
    Ok(Json(c.lock().unwrap().poll(status)?).into_response())
}
async fn put_image(State(c): State<Shared>, data: Bytes) -> Answer {
    Ok(c.lock().unwrap().put_image(&data)?.into_response())
}
async fn image(State(c): State<Shared>, Param(digest): Param<String>) -> Answer {
    let data = c.lock().unwrap().image(&digest)?;
    Ok(data.ok_or_else(|| missing("image"))?.into_response())
}
async fn apply(State(c): State<Shared>, Json(workload): Json<Workload>) -> Answer {
    Ok(Json(c.lock().unwrap().apply(workload)?).into_response())
}
async fn workloads(State(c): State<Shared>) -> Answer {
    Ok(Json(c.lock().unwrap().workloads()?).into_response())
}
async fn remove(State(c): State<Shared>, Param(name): Param<String>) -> Answer {
    let found = c.lock().unwrap().delete(&name)?;
    if found { Ok(StatusCode::OK.into_response()) } else { Err(missing(&name)) }
}
async fn nodes(State(c): State<Shared>) -> Answer {
    Ok(Json(c.lock().unwrap().nodes()?).into_response())
}
async fn forget(State(c): State<Shared>, Param(id): Param<String>) -> Answer {
    let found = c.lock().unwrap().forget_node(&id)?;
    if found { Ok(StatusCode::OK.into_response()) } else { Err(missing(&id)) }
}

#[derive(Deserialize)]
struct LogQuery {
    #[serde(default)]
    after: i64,
    #[serde(default)]
    follow: bool,
}
async fn logs(State(c): State<Shared>, Param((workload, index)): Param<(String, u32)>, Query(q): Query<LogQuery>) -> Answer {
    let found = c.lock().unwrap().logs(&workload, index, q.after, q.follow)?;
    Ok(Json(found.ok_or_else(|| missing(&format!("{workload}-{index}")))?).into_response())
}

pub fn run(data: &Path, port: u16) -> Result<()> {
    std::fs::create_dir_all(data).with_context(|| format!("can't create {}", data.display()))?;
    let cluster: Shared = Arc::new(Mutex::new(Cluster::open(&data.join("k32s.db"))?));
    let ticking = cluster.clone();
    std::thread::spawn(move || {
        let mut last = Instant::now();
        loop {
            std::thread::sleep(Duration::from_secs(1));
            let elapsed = last.elapsed();
            last = Instant::now();
            if let Err(e) = ticking.lock().unwrap().tick(elapsed.as_millis() as u64) {
                eprintln!("{e:#}");
            }
        }
    });
    tokio::runtime::Runtime::new()?.block_on(async {
        let listener = tokio::net::TcpListener::bind((Ipv4Addr::UNSPECIFIED, port)).await;
        let listener = listener.with_context(|| format!("can't listen on port {port}"))?;
        let port = listener.local_addr()?.port();
        discovery::advertise(port);
        println!("k32s server on port {port}, data in {}", data.display());
        let stop = async { drop(tokio::signal::ctrl_c().await) };
        tokio::select! {
            result = axum::serve(listener, router(cluster)) => result?,
            _ = stop => {}
        }
        Ok(())
    })
}
