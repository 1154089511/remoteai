use super::*;
use russh::{
    keys::{ssh_key::private::Ed25519Keypair, HashAlg, PrivateKey},
    server::{self, Server as _},
};
use std::{collections::HashMap, net::SocketAddr, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::{oneshot, Mutex},
};

#[derive(Clone, Default)]
struct ForwardServer {
    listeners: Arc<Mutex<HashMap<u32, oneshot::Sender<()>>>>,
}

impl server::Server for ForwardServer {
    type Handler = ForwardHandler;

    fn new_client(&mut self, _: Option<SocketAddr>) -> Self::Handler {
        ForwardHandler {
            listeners: self.listeners.clone(),
        }
    }
}

struct ForwardHandler {
    listeners: Arc<Mutex<HashMap<u32, oneshot::Sender<()>>>>,
}

impl server::Handler for ForwardHandler {
    type Error = russh::Error;

    async fn auth_password(
        &mut self,
        _: &str,
        _: &str,
    ) -> std::result::Result<server::Auth, Self::Error> {
        Ok(server::Auth::Accept)
    }

    async fn tcpip_forward(
        &mut self,
        address: &str,
        port: &mut u32,
        session: &mut server::Session,
    ) -> std::result::Result<bool, Self::Error> {
        if address != "127.0.0.1" {
            return Ok(false);
        }
        let requested_port = u16::try_from(*port).map_err(|_| russh::Error::RequestDenied)?;
        let listener = TcpListener::bind(("127.0.0.1", requested_port))
            .await
            .map_err(|_| russh::Error::RequestDenied)?;
        let bound_port = listener
            .local_addr()
            .map_err(|_| russh::Error::RequestDenied)?
            .port();
        *port = u32::from(bound_port);
        let ssh = session.handle();
        let (cancel, mut cancelled) = oneshot::channel();
        if self.listeners.lock().await.insert(*port, cancel).is_some() {
            return Ok(false);
        }
        let port = *port;
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = &mut cancelled => break,
                    accepted = listener.accept() => {
                        let Ok((mut socket, origin)) = accepted else { break };
                        let ssh = ssh.clone();
                        tokio::spawn(async move {
                            let channel = ssh.channel_open_forwarded_tcpip(
                                "127.0.0.1", port, origin.ip().to_string(), u32::from(origin.port()),
                            ).await;
                            let Ok(channel) = channel else { return };
                            let _ = tokio::io::copy_bidirectional(&mut socket, &mut channel.into_stream()).await;
                        });
                    }
                }
            }
        });
        Ok(true)
    }

    async fn cancel_tcpip_forward(
        &mut self,
        address: &str,
        port: u32,
        _: &mut server::Session,
    ) -> std::result::Result<bool, Self::Error> {
        if address != "127.0.0.1" {
            return Ok(false);
        }
        let cancel = self.listeners.lock().await.remove(&port);
        if let Some(cancel) = cancel {
            let _ = cancel.send(());
            Ok(true)
        } else {
            Ok(false)
        }
    }
}

fn request(port: u16, fingerprint: String) -> Connect {
    serde_json::from_value(serde_json::json!({
        "endpoint": { "host": "127.0.0.1", "port": port },
        "username": "fixture", "password": "fixture", "fingerprint": fingerprint,
        "size": { "cols": 80, "rows": 24 }
    }))
    .expect("fixture connection")
}

#[test]
fn reverse_forward_accepts_only_loopback_addresses() {
    assert!(is_loopback_address("127.0.0.1"));
    assert!(is_loopback_address("::1"));
    assert!(!is_loopback_address("0.0.0.0"));
    assert!(!is_loopback_address("192.0.2.1"));
    assert!(!is_loopback_address("localhost"));
}

#[tokio::test]
async fn reverse_forward_bridges_loopback_and_closes_the_remote_listener() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let key = PrivateKey::from(Ed25519Keypair::from_seed(&[31; 32]));
        let fingerprint = key.public_key().fingerprint(HashAlg::Sha256).to_string();
        let config = Arc::new(server::Config {
            keys: vec![key],
            ..Default::default()
        });
        let ssh_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ssh_port = ssh_listener.local_addr().unwrap().port();
        let mut handler = ForwardServer::default();
        tokio::spawn(async move {
            let (socket, _) = ssh_listener.accept().await.unwrap();
            if let Ok(session) = server::run_stream(config, socket, handler.new_client(None)).await
            {
                let _ = session.await;
            }
        });

        let local = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let local_address = local.local_addr().unwrap();
        tokio::spawn(async move {
            if let Ok((mut socket, _)) = local.accept().await {
                let mut bytes = [0; 64];
                if let Ok(length) = socket.read(&mut bytes).await {
                    let _ = socket.write_all(&bytes[..length]).await;
                }
            }
        });

        let session = ReverseForwardSession::connect(request(ssh_port, fingerprint))
            .await
            .expect("pinned SSH connection");
        let port = session
            .forward_to(local_address, 0)
            .await
            .expect("reverse forward");
        let mut remote = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        remote.write_all(b"project data").await.unwrap();
        let mut response = [0; 12];
        remote.read_exact(&mut response).await.unwrap();
        assert_eq!(&response, b"project data");
        session.close().await.expect("close SSH forward");
        assert!(TcpStream::connect(("127.0.0.1", port)).await.is_err());
    })
    .await
    .expect("reverse forwarding deadline");
}
