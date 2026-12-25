//! Reverse-forwardable adapter for the existing local Chrome MCP stdio helper.
use std::{net::SocketAddr, process::Stdio};

use tokio::{
    io::{copy, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    process::{Child, Command},
    task::{JoinHandle, JoinSet},
};
use tokio_util::sync::CancellationToken;

const MAX_CLIENTS: usize = 8;

pub(crate) struct ChromeMcpBridge {
    address: SocketAddr,
    cancel: CancellationToken,
    worker: Option<JoinHandle<()>>,
}

impl ChromeMcpBridge {
    pub(crate) async fn start(client_id: String) -> Result<Self, String> {
        if client_id.len() != 64 || !client_id.bytes().all(|value| value.is_ascii_hexdigit()) {
            return Err("client.cliGui.invalidRequest".into());
        }
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|_| "client.cliGui.connectionFailed")?;
        let address = listener
            .local_addr()
            .map_err(|_| "client.cliGui.connectionFailed")?;
        let executable = std::env::current_exe().map_err(|_| "client.cliGui.connectionFailed")?;
        let cancel = CancellationToken::new();
        let worker_cancel = cancel.clone();
        let worker = tokio::spawn(async move {
            serve(listener, executable, client_id, worker_cancel).await;
        });
        Ok(Self {
            address,
            cancel,
            worker: Some(worker),
        })
    }

    pub(crate) fn address(&self) -> SocketAddr {
        self.address
    }
}

impl Drop for ChromeMcpBridge {
    fn drop(&mut self) {
        self.cancel.cancel();
        if let Some(worker) = self.worker.take() {
            worker.abort();
        }
    }
}

async fn serve(
    listener: TcpListener,
    executable: std::path::PathBuf,
    client_id: String,
    cancel: CancellationToken,
) {
    let mut clients = JoinSet::new();
    loop {
        tokio::select! {
            _ = cancel.cancelled() => break,
            Some(_) = clients.join_next(), if !clients.is_empty() => {},
            accepted = listener.accept(), if clients.len() < MAX_CLIENTS => {
                let Ok((stream, address)) = accepted else { break };
                if !address.ip().is_loopback() { continue; }
                let executable = executable.clone();
                let client_id = client_id.clone();
                let client_cancel = cancel.clone();
                clients.spawn(async move {
                    if let Err(error) = proxy_client(stream, executable, client_id, client_cancel).await {
                        eprintln!("Chrome MCP tunnel ended: {error}");
                    }
                });
            }
        }
    }
    cancel.cancel();
    while clients.join_next().await.is_some() {}
}

async fn proxy_client(
    stream: TcpStream,
    executable: std::path::PathBuf,
    client_id: String,
    cancel: CancellationToken,
) -> Result<(), String> {
    let mut command = Command::new(executable);
    command
        .arg(format!("--chrome-mcp={client_id}"))
        // The GUI owns a plugin host for its own workers, but this helper is a
        // standalone STDIO bridge for the VM. Inheriting the host would make it
        // hand its streams back to this process and exit before serving MCP.
        .env_remove(crate::windows_plugin_host::HOST_ENV)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(0x0800_0000);
    let mut child = command
        .spawn()
        .map_err(|_| "could not start local Chrome MCP helper".to_owned())?;
    pump(stream, &mut child, cancel).await;
    let _ = child.kill().await;
    let _ = child.wait().await;
    Ok(())
}

async fn pump(mut socket: TcpStream, child: &mut Child, cancel: CancellationToken) {
    let Some(mut input) = child.stdin.take() else {
        return;
    };
    let Some(mut output) = child.stdout.take() else {
        return;
    };
    let (mut socket_read, mut socket_write) = socket.split();
    let up = copy(&mut socket_read, &mut input);
    let down = copy(&mut output, &mut socket_write);
    let upstream_closed = {
        tokio::pin!(up, down);
        tokio::select! {
            _ = &mut up => true,
            _ = &mut down => false,
            _ = cancel.cancelled() => false,
        }
    };
    if upstream_closed {
        let _ = input.shutdown().await;
    }
}
