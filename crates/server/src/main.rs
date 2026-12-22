//! Serves the web UI and the JSON API behind it. Only reads the database.

mod alerts;
mod arrivals;
mod assets;
mod compare;
mod live;
mod network;
mod places;
mod state;
mod status;
mod updates;
mod vehicles;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Result, ensure};
use axum::Router;
use axum::routing::get;
use clap::Parser;
use spork_core::config::Config;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::signal::unix::{SignalKind, signal};
use tower_http::compression::CompressionLayer;
use tracing::info;

#[derive(Parser)]
#[command(version, about = "Serves the Spork Transit web app")]
struct Args {
    #[arg(long, default_value = "spork.toml")]
    config: PathBuf,
    /// Use 0.0.0.0:8080 to allow other devices on the network.
    #[arg(long, default_value = "127.0.0.1:8080")]
    listen: SocketAddr,
    /// Exit with an error unless a server on the --listen port is answering.
    #[arg(long)]
    check: bool,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    let args = Args::parse();
    if args.check {
        return tokio::time::timeout(Duration::from_secs(5), check(args.listen.port())).await?;
    }
    let app = state::App::new(Config::load(&args.config)?)?;

    let feed = Router::new()
        .route("/lines", get(network::lines))
        .route("/lines/{line}", get(network::line))
        .route("/lines/{line}/history", get(live::history))
        .route("/network", get(network::shapes))
        .route("/stops", get(network::stops))
        .route("/stops/{stop}", get(places::stop))
        .route("/vehicles", get(updates::vehicles))
        .route("/events", get(updates::events))
        .route("/runs/{run}", get(live::run))
        .route("/runs/{run}/compare", get(compare::compare))
        .route("/stops/{stop}/departed", get(vehicles::departed))
        .route("/vehicles/{vehicle}", get(vehicles::vehicle))
        .route("/nearby", get(places::nearby))
        .route("/search", get(places::search))
        .route("/alerts", get(alerts::list))
        .route("/status", get(status::status));
    let router = Router::new()
        .route("/api/feeds", get(state::feeds))
        .nest("/api/{feed}", feed)
        .fallback(assets::serve)
        .layer(CompressionLayer::new())
        .with_state(app.clone());

    let listener = tokio::net::TcpListener::bind(args.listen).await?;
    info!("listening on http://{}", listener.local_addr()?);
    updates::spawn(&app);
    let stop = async move {
        stop_requested().await;
        // Event streams would otherwise keep us running.
        app.close_streams();
    };
    axum::serve(listener, router).with_graceful_shutdown(stop).await?;
    Ok(())
}

/// Ctrl+C in a terminal, or SIGTERM from Docker or systemd.
async fn stop_requested() {
    let mut term = signal(SignalKind::terminate()).expect("can install a signal handler");
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = term.recv() => {}
    }
}

/// For container health checks, so that the image doesn't need curl.
async fn check(port: u16) -> Result<()> {
    let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port)).await?;
    stream.write_all(b"GET /api/feeds HTTP/1.0\r\n\r\n").await?;
    let mut reply = String::new();
    stream.read_to_string(&mut reply).await?;
    let status = reply.lines().next().unwrap_or("nothing");
    ensure!(status.contains(" 200 "), "server answered {status}");
    Ok(())
}
