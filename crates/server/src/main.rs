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
mod vehicles;

use std::net::SocketAddr;
use std::path::PathBuf;

use anyhow::Result;
use axum::Router;
use axum::routing::get;
use clap::Parser;
use spork_core::config::Config;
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
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    let args = Args::parse();
    let app = state::App::new(Config::load(&args.config)?)?;

    let feed = Router::new()
        .route("/lines", get(network::lines))
        .route("/lines/{line}", get(network::line))
        .route("/lines/{line}/history", get(live::history))
        .route("/network", get(network::shapes))
        .route("/stops", get(network::stops))
        .route("/stops/{stop}", get(places::stop))
        .route("/vehicles", get(live::all))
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
        .with_state(app);

    let listener = tokio::net::TcpListener::bind(args.listen).await?;
    info!("listening on http://{}", listener.local_addr()?);
    axum::serve(listener, router)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    Ok(())
}
