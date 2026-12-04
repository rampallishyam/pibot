use std::net::SocketAddr;

use pibot_core::Error;
use tokio::net::TcpListener;
use tracing_subscriber::EnvFilter;

use crate::config::{
    api_token_path, ensure_api_is_authenticated, is_loopback_bind, load_or_create_api_token,
    RuntimeConfig,
};
use crate::http::router;
use crate::state::build_state;

pub fn init_tracing() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .try_init();
}

pub async fn run(mut config: RuntimeConfig) -> Result<(), Error> {
    init_tracing();
    if config.insecure {
        config.token = None;
        eprintln!(
            "warning: API authentication is disabled (--insecure or insecure = true). Anyone who can reach {} can register an agent and run a command.",
            config.bind
        );
    } else if config
        .token
        .as_deref()
        .is_none_or(|token| token.trim().is_empty())
    {
        let path = api_token_path(&config.data_dir);
        let token = load_or_create_api_token(&config.data_dir)?;
        config.token = Some(token);
        eprintln!("pibot API token file: {} (mode 0600)", path.display());
    } else {
        eprintln!(
            "pibot API authentication is using PIBOT_TOKEN or the config token (not {})",
            api_token_path(&config.data_dir).display()
        );
    }
    ensure_api_is_authenticated(config.token.as_deref(), config.insecure)?;
    if !is_loopback_bind(&config.bind) {
        tracing::warn!(
            "SECURITY: pibot is listening on non-loopback address {}. Registering an agent runs whatever command you give it. Keep the API token private and list every Host you expect in allowed_hosts.",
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
    eprintln!(
        "pibot {} listening on http://{bound}",
        env!("CARGO_PKG_VERSION")
    );
    tracing::info!("pibot listening on http://{bound}");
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
