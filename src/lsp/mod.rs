mod backend;
mod scan;
mod state;
#[cfg(test)]
mod tests;
mod text;

use std::io;
use tower_lsp_server::{LspService, Server};

// Starts the LSP server on standard input/output. This is the entrypoint for `tagref lsp`.
pub fn serve() -> Result<(), String> {
    // Logs must go to stderr; stdout is the protocol channel.
    let _ = tracing_subscriber::fmt()
        .with_writer(io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .try_init();

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|error| format!("Error starting the async runtime: {error}"))?;

    runtime.block_on(async {
        let stdin = tokio::io::stdin();
        let stdout = tokio::io::stdout();

        let (service, socket) = LspService::new(backend::Backend::new);
        Server::new(stdin, stdout, socket).serve(service).await;
        Ok(())
    })
}
