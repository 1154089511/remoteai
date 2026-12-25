//! Isolated multi-CLI worker. All process and filesystem work stays off the UI thread.
mod node;
mod process;
mod protocol;
mod remote_workspace;
#[cfg(windows)]
mod windows_job;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tauri::{AppHandle, Manager, State};
use tokio::sync::Mutex;

pub(crate) use node::executable as node_executable;
pub(crate) use protocol::Request;
type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
pub(super) enum Error {
    #[error("client.cliGui.nodeRequired")]
    Startup,
    #[error("client.cliGui.connectionFailed")]
    Connection,
    #[error("client.cliGui.invalidRequest")]
    Invalid,
    #[error("{0}")]
    Worker(String),
}

#[derive(Default)]
pub(crate) struct CliGuiState {
    client: Mutex<Option<Arc<process::Client>>>,
    remote_workspace: remote_workspace::RemoteWorkspaceManager,
    shutting_down: AtomicBool,
    shutdown_complete: AtomicBool,
}

impl CliGuiState {
    async fn shutdown(&self) -> Vec<String> {
        let client = self.client.lock().await.take();
        if let Some(client) = client {
            client.shutdown().await;
        }
        self.remote_workspace.close_all().await
    }
}

pub(crate) fn defer_exit(app: &AppHandle, api: &tauri::ExitRequestApi, code: Option<i32>) -> bool {
    let state = app.state::<CliGuiState>();
    if state.shutdown_complete.load(Ordering::Acquire) {
        return false;
    }
    if !state.shutting_down.load(Ordering::Acquire) && !state.remote_workspace.has_sessions() {
        return false;
    }
    api.prevent_exit();
    if state
        .shutting_down
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_ok()
    {
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            let state = app.state::<CliGuiState>();
            let failed = state.shutdown().await;
            if !failed.is_empty() {
                eprintln!(
                    "Remote Claude workspace cleanup failed for {} session(s)",
                    failed.len()
                );
            }
            state.shutdown_complete.store(true, Ordering::Release);
            app.exit(code.unwrap_or_default());
        });
    }
    true
}

#[tauri::command]
pub(crate) async fn cli_gui_request(
    app: AppHandle,
    state: State<'_, CliGuiState>,
    request: Request,
) -> std::result::Result<serde_json::Value, String> {
    execute(app, &state, request)
        .await
        .map_err(|error| error.to_string())
}

async fn execute(
    app: AppHandle,
    state: &CliGuiState,
    request: Request,
) -> Result<serde_json::Value> {
    if state.shutting_down.load(Ordering::Acquire) {
        return Err(Error::Connection);
    }
    let mut request = request.prepare(&app).await?;
    if let Some((target, cwd)) = request.remote_target() {
        let context = state
            .remote_workspace
            .prepare(
                &app,
                &target.profile_id,
                target.profile_revision,
                std::path::Path::new(cwd),
            )
            .await
            .map_err(Error::Worker)?;
        request.set_remote_workspace(context);
    }
    let remote_workspace_token = request.remote_workspace_token().map(str::to_owned);
    let result = async {
        let client = {
            let mut current = state.client.lock().await;
            if !current.as_ref().is_some_and(|client| client.alive()) {
                *current = Some(process::Client::start(app).await?);
            }
            Arc::clone(current.as_ref().ok_or(Error::Connection)?)
        };
        client.request(request).await
    }
    .await;
    if result.is_err() {
        if let Some(token) = remote_workspace_token {
            let _ = state.remote_workspace.close(&token).await;
        }
    }
    result
}
