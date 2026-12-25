//! Loopback-only remote TCP forwarding for short-lived, explicitly authorized SSH workflows.
use crate::{connection, Connect, Error, ExecutionOptions, Result};
use russh::{client, Disconnect};
use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::TcpStream,
    sync::{Mutex, Semaphore},
    task::JoinSet,
};

#[cfg(test)]
#[path = "reverse_forward_tests.rs"]
mod tests;

const MAX_CHANNELS: usize = 32;
const FORWARD_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Default)]
struct Destinations(Mutex<HashMap<u32, SocketAddr>>);

/// The SSH handler owns relay tasks. Dropping the SSH session cancels them.
pub(crate) struct Forwarder {
    destinations: Arc<Destinations>,
    slots: Arc<Semaphore>,
    tasks: JoinSet<()>,
}

impl Forwarder {
    fn new(destinations: Arc<Destinations>) -> Self {
        Self {
            destinations,
            slots: Arc::new(Semaphore::new(MAX_CHANNELS)),
            tasks: JoinSet::new(),
        }
    }

    pub(crate) async fn accept(
        &mut self,
        channel: russh::Channel<client::Msg>,
        connected_address: &str,
        connected_port: u32,
        reply: client::ChannelOpenHandle,
    ) {
        while self.tasks.try_join_next().is_some() {}
        if !is_loopback_address(connected_address) {
            return;
        }
        let local = self
            .destinations
            .0
            .lock()
            .await
            .get(&connected_port)
            .copied();
        let Some(local) = local else { return };
        let Ok(permit) = self.slots.clone().try_acquire_owned() else {
            return;
        };
        reply.accept().await;
        self.tasks.spawn(async move {
            let _permit = permit;
            let mut remote = channel.into_stream();
            let Ok(Ok(mut local)) =
                tokio::time::timeout(FORWARD_TIMEOUT, TcpStream::connect(local)).await
            else {
                return;
            };
            let _ = tokio::io::copy_bidirectional(&mut remote, &mut local).await;
        });
    }
}

fn is_loopback_address(value: &str) -> bool {
    value
        .parse::<IpAddr>()
        .is_ok_and(|address| address.is_loopback())
}

/// One verified SSH connection can expose several local loopback services to the remote host.
/// Remote listeners are always requested on `127.0.0.1`; destinations must also be local loopback.
pub struct ReverseForwardSession {
    session: Arc<client::Handle<connection::HostKey>>,
    destinations: Arc<Destinations>,
    ports: Mutex<Vec<u32>>,
}

impl ReverseForwardSession {
    pub async fn connect(request: Connect) -> Result<Self> {
        request.validate()?;
        let destinations = Arc::new(Destinations::default());
        let forwarder = Forwarder::new(destinations.clone());
        let session = connection::connect_with_forwarder(&request, None, Some(forwarder)).await?;
        Ok(Self {
            session: Arc::new(session),
            destinations,
            ports: Mutex::new(Vec::new()),
        })
    }

    /// Ask the SSH server for a loopback listener. `remote_port == 0` requests an available port.
    pub async fn forward_to(&self, local: SocketAddr, remote_port: u16) -> Result<u16> {
        if !local.ip().is_loopback() || local.port() == 0 {
            return Err(Error::Invalid);
        }
        let port = self
            .session
            .tcpip_forward("127.0.0.1", u32::from(remote_port))
            .await
            .map_err(|_| Error::Connection)?;
        if !(1..=u16::MAX as u32).contains(&port) {
            return Err(Error::Connection);
        }
        let mut destinations = self.destinations.0.lock().await;
        if destinations.contains_key(&port) {
            return Err(Error::Conflict);
        }
        destinations.insert(port, local);
        drop(destinations);
        self.ports.lock().await.push(port);
        Ok(port as u16)
    }

    /// Start an SSH exec channel and expose its stdin/stdout as an async byte stream.
    pub async fn exec(&self, command: String) -> Result<RemoteProcess> {
        let options = ExecutionOptions {
            command,
            timeout_seconds: 120,
        };
        options.validate()?;
        tokio::time::timeout(Duration::from_secs(options.timeout_seconds), async {
            let channel = self
                .session
                .channel_open_session()
                .await
                .map_err(|_| Error::Connection)?;
            channel
                .exec(true, options.command.as_bytes())
                .await
                .map_err(|_| Error::Connection)?;
            Ok(RemoteProcess(channel.into_stream()))
        })
        .await
        .map_err(|_| Error::Connection)?
    }

    /// Explicitly close remote listeners and the authenticated SSH transport.
    pub async fn disconnect(&self) -> Result<()> {
        let ports = std::mem::take(&mut *self.ports.lock().await);
        for port in ports {
            self.destinations.0.lock().await.remove(&port);
            let _ = self.session.cancel_tcpip_forward("127.0.0.1", port).await;
        }
        self.session
            .disconnect(Disconnect::ByApplication, "", "")
            .await
            .map_err(|_| Error::Connection)
    }

    pub async fn close(self) -> Result<()> {
        self.disconnect().await
    }
}

/// A persistent remote process connected to an SSH exec channel.
pub struct RemoteProcess(russh::ChannelStream<client::Msg>);

impl RemoteProcess {
    pub fn into_stream(self) -> russh::ChannelStream<client::Msg> {
        self.0
    }
}

impl AsyncRead for RemoteProcess {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buffer: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.0).poll_read(cx, buffer)
    }
}

impl AsyncWrite for RemoteProcess {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        bytes: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        std::pin::Pin::new(&mut self.0).poll_write(cx, bytes)
    }

    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.0).poll_flush(cx)
    }

    fn poll_shutdown(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.0).poll_shutdown(cx)
    }
}
