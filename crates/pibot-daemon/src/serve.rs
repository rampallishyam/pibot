use std::net::SocketAddr;

use pibot_core::Error;
use tokio::net::TcpListener;
use tracing_subscriber::EnvFilter;

use crate::config::{ensure_bind_is_authenticated, is_loopback_bind, RuntimeConfig};
use crate::http::router;
use crate::state::build_state;

pub fn init_tracing() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .try_init();
}

pub async fn run(config: RuntimeConfig) -> Result<(), Error> {
    init_tracing();
    ensure_bind_is_authenticated(&config.bind, config.token.as_deref(), config.insecure)?;
    if !is_loopback_bind(&config.bind) {
        tracing::warn!(
            "SECURITY: pibot is listening on non-loopback address {}. Registering an agent runs whatever command you give it. Keep a bearer token set and list every Host you expect in allowed_hosts.",
            config.bind
        );
    }
    let state = build_state(config.clone()).await?;
    let addr: SocketAddr = config
        .bind
        .parse()
        .map_err(|err| Error::Message(format!("bind address: {err}")))?;
    let listener = TcpListener::bind(addr)
        .await
        .map_err(|err| Error::Message(format!("listen: {err}")))?;
    let bound = listener
        .local_addr()
        .map_err(|err| Error::Message(err.to_string()))?;
    tracing::info!(
        "pibot {} listening on http://{bound}",
        env!("CARGO_PKG_VERSION")
    );
    let app = router(state.clone());
    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            shutdown_signal().await;
            if let Err(err) = state.team().shutdown().await {
                tracing::warn!("shutdown: {err}");
            }
        })
        .await
        .map_err(|err| Error::Message(err.to_string()))?;
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut signal) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            signal.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
    }
    tracing::info!("shutdown signal received");
}
