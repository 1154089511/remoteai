//! A short-lived SafeCode-style project mount and local Chrome MCP reverse tunnel.
mod chrome;
mod webdav;

pub(crate) use webdav::{DavError, WebDavBridge};

use std::{
    collections::HashMap,
    net::SocketAddr,
    path::Path,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};

use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    sync::{Mutex, OwnedMutexGuard},
    task::JoinHandle,
};
use tokio_util::sync::CancellationToken;

use crate::chrome_plugin;
use csw_ssh_client::{RemoteProcess, ReverseForwardSession};

const MAX_HANDSHAKE_BYTES: usize = 64 * 1024;
const MAX_REMOTE_ARGS: usize = 128;
const MAX_REMOTE_ARG_BYTES: usize = 4096;
const MAX_REMOTE_RESULT_BYTES: usize = 64 * 1024;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct RemoteWorkspaceContext {
    pub(crate) address: String,
    pub(crate) bridge_token: String,
    pub(crate) workspace_token: String,
    pub(crate) profile_id: String,
    pub(crate) profile_revision: u64,
    pub(crate) remote_cwd: String,
    pub(crate) remote_config_dir: String,
}

#[derive(Default)]
pub(crate) struct RemoteWorkspaceManager {
    sessions: Arc<Mutex<HashMap<String, Arc<RemoteWorkspaceSession>>>>,
    bridge: Mutex<Option<BridgeServer>>,
    active_sessions: AtomicUsize,
}

struct BridgeServer {
    address: SocketAddr,
    token: String,
    cancel: CancellationToken,
    worker: JoinHandle<()>,
}

struct RemoteWorkspaceSession {
    ssh: ReverseForwardSession,
    _webdav: WebDavBridge,
    _chrome: chrome::ChromeMcpBridge,
    workspace_token: String,
    remote_cwd: String,
    remote_mcp_config: String,
    remote_config_dir: String,
    remote_state_dir: String,
    active_processes: AtomicUsize,
    lifecycle: Arc<Mutex<()>>,
}

struct ActiveProcess {
    session: Arc<RemoteWorkspaceSession>,
    _lifecycle: OwnedMutexGuard<()>,
}

impl Drop for ActiveProcess {
    fn drop(&mut self) {
        self.session.active_processes.fetch_sub(1, Ordering::AcqRel);
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BridgeRequest {
    bridge_token: String,
    workspace_token: String,
    op: String,
    #[serde(default)]
    args: Vec<String>,
    local_port: Option<u16>,
    #[serde(default)]
    environment: HashMap<String, String>,
}

impl RemoteWorkspaceManager {
    pub(crate) fn has_sessions(&self) -> bool {
        self.active_sessions.load(Ordering::Acquire) != 0
    }

    pub(crate) async fn prepare(
        &self,
        app: &tauri::AppHandle,
        profile_id: &str,
        profile_revision: u64,
        project_root: &Path,
    ) -> Result<RemoteWorkspaceContext, String> {
        let server = self.ensure_bridge().await?;
        let profile_id = profile_id.to_owned();
        let profile_id_for_context = profile_id.clone();
        let app_handle = app.clone();
        let connection = tauri::async_runtime::spawn_blocking(move || {
            crate::cloud::agent_ssh_connection(&app_handle, &profile_id, profile_revision)
        })
        .await
        .map_err(|_| "client.ssh.connectionFailed".to_owned())?
        .map_err(|error| error.to_string())?;

        let app_handle = app.clone();
        let chrome_id = tauri::async_runtime::spawn_blocking(move || {
            chrome_plugin::remote_mcp_client_id(&app_handle)
        })
        .await
        .map_err(|_| "client.cliGui.browserMcpUnavailable".to_owned())??;

        let webdav = WebDavBridge::start(project_root).map_err(|error| match error {
            DavError::InvalidRoot => "client.cliGui.invalidRequest",
            DavError::Start => "client.cliGui.remoteWorkspaceUnavailable",
        })?;
        let chrome = chrome::ChromeMcpBridge::start(chrome_id).await?;
        let ssh = ReverseForwardSession::connect(connection)
            .await
            .map_err(|_| "client.ssh.connectionFailed".to_owned())?;
        let webdav_port = ssh
            .forward_to(webdav.address(), 0)
            .await
            .map_err(|_| "client.cliGui.remoteWorkspaceUnavailable".to_owned())?;
        let chrome_port = ssh
            .forward_to(chrome.address(), 0)
            .await
            .map_err(|_| "client.cliGui.browserMcpUnavailable".to_owned())?;

        let workspace_token = random_token();
        let mut remote = RemoteWorkspaceSession {
            ssh,
            _webdav: webdav,
            _chrome: chrome,
            workspace_token: workspace_token.clone(),
            remote_cwd: String::new(),
            remote_mcp_config: String::new(),
            remote_config_dir: String::new(),
            remote_state_dir: String::new(),
            active_processes: AtomicUsize::new(0),
            lifecycle: Arc::new(Mutex::new(())),
        };
        let payload = json!({
            "workspace": workspace_token,
            "webdavPort": webdav_port,
            "webdavPassword": remote._webdav.password(),
            "chromePort": chrome_port,
        });
        let prepared = match remote_python(&remote.ssh, PREPARE_SCRIPT, payload).await {
            Ok(prepared) => prepared,
            Err(error) => {
                cleanup_remote_workspace(&remote.ssh, &workspace_token).await;
                return Err(error);
            }
        };
        let paths = (|| {
            let path = |key: &str| {
                prepared
                    .get(key)
                    .and_then(Value::as_str)
                    .filter(|value| value.starts_with('/') && !value.contains('\0'))
                    .map(str::to_owned)
                    .ok_or_else(|| "client.cliGui.remoteWorkspaceUnavailable".to_owned())
            };
            Ok::<_, String>((
                path("cwd")?,
                path("mcpConfig")?,
                path("configDir")?,
                path("stateDir")?,
            ))
        })();
        let (cwd, mcp_config, config_dir, state_dir) = match paths {
            Ok(paths) => paths,
            Err(error) => {
                cleanup_remote_workspace(&remote.ssh, &workspace_token).await;
                return Err(error);
            }
        };

        remote.remote_cwd = cwd;
        remote.remote_mcp_config = mcp_config;
        remote.remote_config_dir = config_dir.clone();
        remote.remote_state_dir = state_dir;
        let remote = Arc::new(remote);
        self.sessions
            .lock()
            .await
            .insert(workspace_token.clone(), Arc::clone(&remote));
        self.active_sessions.fetch_add(1, Ordering::AcqRel);

        Ok(RemoteWorkspaceContext {
            address: server.address.to_string(),
            bridge_token: server.token,
            workspace_token,
            profile_id: profile_id_for_context,
            profile_revision,
            remote_cwd: remote.remote_cwd.clone(),
            remote_config_dir: config_dir,
        })
    }

    async fn ensure_bridge(&self) -> Result<BridgeDescriptor, String> {
        let mut current = self.bridge.lock().await;
        if let Some(server) = current.as_ref() {
            return Ok(BridgeDescriptor {
                address: server.address,
                token: server.token.clone(),
            });
        }
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|_| "client.cliGui.remoteWorkspaceUnavailable".to_owned())?;
        let address = listener
            .local_addr()
            .map_err(|_| "client.cliGui.remoteWorkspaceUnavailable".to_owned())?;
        if !address.ip().is_loopback() {
            return Err("client.cliGui.remoteWorkspaceUnavailable".to_owned());
        }
        let token = random_token();
        let cancel = CancellationToken::new();
        let worker = tokio::spawn(serve_bridge(
            listener,
            Arc::clone(&self.sessions),
            token.clone(),
            cancel.clone(),
        ));
        *current = Some(BridgeServer {
            address,
            token: token.clone(),
            cancel,
            worker,
        });
        Ok(BridgeDescriptor { address, token })
    }

    pub(crate) async fn close(&self, workspace_token: &str) -> Result<(), String> {
        let session = self
            .sessions
            .lock()
            .await
            .get(workspace_token)
            .cloned()
            .ok_or_else(|| "client.cliGui.remoteWorkspaceUnavailable".to_owned())?;
        session.unmount().await?;
        session
            .ssh
            .disconnect()
            .await
            .map_err(|_| "client.cliGui.remoteWorkspaceUnavailable".to_owned())?;
        if self.sessions.lock().await.remove(workspace_token).is_some() {
            self.active_sessions.fetch_sub(1, Ordering::AcqRel);
        }
        Ok(())
    }

    pub(crate) async fn close_all(&self) -> Vec<String> {
        let tokens = self
            .sessions
            .lock()
            .await
            .keys()
            .cloned()
            .collect::<Vec<_>>();
        let mut failed = Vec::new();
        for token in tokens {
            if self.close(&token).await.is_err() {
                failed.push(token);
            }
        }
        failed
    }
}

impl Drop for BridgeServer {
    fn drop(&mut self) {
        self.cancel.cancel();
        self.worker.abort();
    }
}

#[derive(Clone)]
struct BridgeDescriptor {
    address: SocketAddr,
    token: String,
}

impl RemoteWorkspaceSession {
    async fn begin_process(self: &Arc<Self>) -> Result<ActiveProcess, String> {
        let lifecycle = Arc::clone(&self.lifecycle).lock_owned().await;
        self.active_processes.fetch_add(1, Ordering::AcqRel);
        Ok(ActiveProcess {
            session: Arc::clone(self),
            _lifecycle: lifecycle,
        })
    }

    async fn forward_to_loopback(&self, port: u16) -> Result<u16, String> {
        if port == 0 {
            return Err("client.cliGui.invalidRequest".to_owned());
        }
        self.ssh
            .forward_to(SocketAddr::from(([127, 0, 0, 1], port)), 0)
            .await
            .map_err(|_| "client.cliGui.remoteWorkspaceUnavailable".to_owned())
    }

    async fn start_claude(&self, args: &[String]) -> Result<RemoteProcess, String> {
        if args.len() > MAX_REMOTE_ARGS
            || args.iter().any(|value| {
                value.is_empty()
                    || value.len() > MAX_REMOTE_ARG_BYTES
                    || value.contains('\0')
                    || value.chars().any(char::is_control)
            })
        {
            return Err("client.cliGui.invalidRequest".to_owned());
        }
        let environment = format!("{}/claude-env.json", self.remote_state_dir);
        let mut inner = format!(
            "cd -- {} && exec python3 -c {} {} {} --",
            shell_quote(&self.remote_cwd),
            shell_quote(CLAUDE_LAUNCH_SCRIPT),
            shell_quote(&self.remote_mcp_config),
            shell_quote(&environment),
        );
        for arg in args {
            inner.push(' ');
            inner.push_str(&shell_quote(arg));
        }
        // Keep the SSH stream protocol-clean; remote launch diagnostics go to a per-session log.
        let log = format!("{}/claude-stderr.log", self.remote_config_dir);
        let inner = format!("{inner} 2>{}", shell_quote(&log));
        let command = format!("bash -c {}", shell_quote(&inner));
        self.ssh
            .exec(command)
            .await
            .map_err(|_| "client.cliGui.remoteClaudeUnavailable".to_owned())
    }

    async fn configure_environment(
        &self,
        environment: HashMap<String, String>,
    ) -> Result<(), String> {
        let _lifecycle = self.lifecycle.lock().await;
        if self.active_processes.load(Ordering::Acquire) != 0
            || !valid_claude_environment(&environment)
            || environment.get("CLAUDE_CONFIG_DIR") != Some(&self.remote_config_dir)
        {
            return Err("client.cliGui.invalidRequest".to_owned());
        }
        let payload = json!({
            "workspace": self.workspace_token,
            "environment": environment,
        });
        remote_python(&self.ssh, CONFIGURE_SCRIPT, payload).await?;
        Ok(())
    }

    async fn unmount(&self) -> Result<(), String> {
        let _lifecycle = self.lifecycle.lock().await;
        if self.active_processes.load(Ordering::Acquire) != 0 {
            return Err("client.cliGui.busy".to_owned());
        }
        let payload = json!({ "workspace": self.workspace_token });
        remote_python(&self.ssh, UNMOUNT_SCRIPT, payload).await?;
        Ok(())
    }
}

async fn serve_bridge(
    listener: TcpListener,
    sessions: Arc<Mutex<HashMap<String, Arc<RemoteWorkspaceSession>>>>,
    bridge_token: String,
    cancel: CancellationToken,
) {
    let mut tasks = tokio::task::JoinSet::new();
    loop {
        tokio::select! {
            _ = cancel.cancelled() => break,
            Some(_) = tasks.join_next(), if !tasks.is_empty() => {},
            accepted = listener.accept() => {
                let Ok((stream, address)) = accepted else { break };
                if !address.ip().is_loopback() {
                    continue;
                }
                let sessions = Arc::clone(&sessions);
                let bridge_token = bridge_token.clone();
                tasks.spawn(async move {
                    if let Err(error) = handle_bridge(stream, sessions, &bridge_token).await {
                        eprintln!("CLI remote workspace bridge ended: {error}");
                    }
                });
            }
        }
    }
    cancel.cancel();
    while tasks.join_next().await.is_some() {}
}

async fn handle_bridge(
    mut stream: TcpStream,
    sessions: Arc<Mutex<HashMap<String, Arc<RemoteWorkspaceSession>>>>,
    expected_bridge_token: &str,
) -> Result<(), String> {
    let mut reader = BufReader::new(stream);
    let mut line = Vec::new();
    let bytes = reader
        .read_until(b'\n', &mut line)
        .await
        .map_err(|_| "bridge read failed".to_owned())?;
    if bytes == 0 || bytes > MAX_HANDSHAKE_BYTES || line.len() > MAX_HANDSHAKE_BYTES {
        return send_bridge_error(reader.get_mut(), "client.cliGui.invalidRequest").await;
    }
    let request: BridgeRequest = match serde_json::from_slice(&line) {
        Ok(value) => value,
        Err(_) => return send_bridge_error(reader.get_mut(), "client.cliGui.invalidRequest").await,
    };
    if !constant_time_equal(&request.bridge_token, expected_bridge_token) {
        return send_bridge_error(reader.get_mut(), "client.cliGui.invalidRequest").await;
    }
    let session = sessions
        .lock()
        .await
        .get(&request.workspace_token)
        .cloned()
        .ok_or_else(|| "client.cliGui.remoteWorkspaceUnavailable".to_owned())?;
    stream = reader.into_inner();
    match request.op.as_str() {
        "configure" => {
            session.configure_environment(request.environment).await?;
            send_bridge_ok(&mut stream, None).await
        }
        "forward" => {
            let port = request
                .local_port
                .ok_or_else(|| "client.cliGui.invalidRequest".to_owned())?;
            let remote_port = session.forward_to_loopback(port).await?;
            send_bridge_ok(&mut stream, Some(remote_port)).await
        }
        "run" => {
            let _active = session.begin_process().await?;
            // Do not acknowledge process creation until the remote SSH exec channel exists.
            // Otherwise the local CLI proxy sees a successful handshake and can report a
            // failed remote launch as a clean, empty Claude response.
            let mut process = match session.start_claude(&request.args).await {
                Ok(process) => process,
                Err(error) => return send_bridge_error(&mut stream, &error).await,
            };
            send_bridge_ok(&mut stream, None).await?;
            tokio::io::copy_bidirectional(&mut stream, &mut process)
                .await
                .map(|_| ())
                .map_err(|_| "remote Claude stream failed".to_owned())
        }
        "close" => {
            session.unmount().await?;
            session
                .ssh
                .disconnect()
                .await
                .map_err(|_| "client.cliGui.remoteWorkspaceUnavailable".to_owned())?;
            sessions.lock().await.remove(&request.workspace_token);
            send_bridge_ok(&mut stream, None).await
        }
        _ => send_bridge_error(&mut stream, "client.cliGui.invalidRequest").await,
    }
}

async fn send_bridge_ok(stream: &mut TcpStream, remote_port: Option<u16>) -> Result<(), String> {
    let mut value = json!({ "ok": true });
    if let Some(port) = remote_port {
        value["remotePort"] = json!(port);
    }
    stream
        .write_all(serde_json::to_string(&value).unwrap_or_default().as_bytes())
        .await
        .map_err(|_| "bridge write failed".to_owned())?;
    stream
        .write_all(b"\n")
        .await
        .map_err(|_| "bridge write failed".to_owned())
}

async fn send_bridge_error(stream: &mut TcpStream, error: &str) -> Result<(), String> {
    let value = json!({ "ok": false, "error": error });
    stream
        .write_all(serde_json::to_string(&value).unwrap_or_default().as_bytes())
        .await
        .map_err(|_| "bridge write failed".to_owned())?;
    stream
        .write_all(b"\n")
        .await
        .map_err(|_| "bridge write failed".to_owned())
}

async fn remote_python(
    ssh: &ReverseForwardSession,
    script: &str,
    payload: Value,
) -> Result<Value, String> {
    let command = format!("python3 -c {}", shell_quote(script));
    let mut process = ssh
        .exec(command)
        .await
        .map_err(|_| "client.cliGui.remoteWorkspaceUnavailable".to_owned())?;
    let mut input = serde_json::to_vec(&payload)
        .map_err(|_| "client.cliGui.remoteWorkspaceUnavailable".to_owned())?;
    input.push(b'\n');
    process
        .write_all(&input)
        .await
        .map_err(|_| "client.cliGui.remoteWorkspaceUnavailable".to_owned())?;
    process
        .shutdown()
        .await
        .map_err(|_| "client.cliGui.remoteWorkspaceUnavailable".to_owned())?;
    let mut output = Vec::new();
    tokio::time::timeout(
        Duration::from_secs(90),
        process
            .take(MAX_REMOTE_RESULT_BYTES as u64)
            .read_to_end(&mut output),
    )
    .await
    .map_err(|_| "client.cliGui.remoteWorkspaceUnavailable".to_owned())?
    .map_err(|_| "client.cliGui.remoteWorkspaceUnavailable".to_owned())?;
    let result: Value = serde_json::from_slice(&output)
        .map_err(|_| "client.cliGui.remoteWorkspaceUnavailable".to_owned())?;
    if let Some(error) = result.get("error").and_then(Value::as_str) {
        return Err(match error {
            "davfsMissing" => "client.cliGui.remoteMountUnavailable".to_owned(),
            "claudeMissing" => "client.cliGui.remoteClaudeUnavailable".to_owned(),
            "mountFailed" => "client.cliGui.remoteMountFailed".to_owned(),
            "unmountFailed" => "client.cliGui.remoteUnmountFailed".to_owned(),
            "unsafePath" => "client.cliGui.remoteWorkspaceUnavailable".to_owned(),
            _ => "client.cliGui.remoteWorkspaceUnavailable".to_owned(),
        });
    }
    Ok(result)
}

async fn cleanup_remote_workspace(ssh: &ReverseForwardSession, workspace_token: &str) {
    let _ = remote_python(ssh, UNMOUNT_SCRIPT, json!({ "workspace": workspace_token })).await;
    let _ = ssh.disconnect().await;
}

fn random_token() -> String {
    let mut bytes = [0; 32];
    rand::rng().fill_bytes(&mut bytes);
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn constant_time_equal(left: &str, right: &str) -> bool {
    let left = left.as_bytes();
    let right = right.as_bytes();
    if left.len() != right.len() {
        return false;
    }
    left.iter()
        .zip(right)
        .fold(0u8, |difference, (a, b)| difference | (a ^ b))
        == 0
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}

fn valid_claude_environment(environment: &HashMap<String, String>) -> bool {
    const KEYS: &[&str] = &[
        "ANTHROPIC_BASE_URL",
        "ANTHROPIC_AUTH_TOKEN",
        "ANTHROPIC_API_KEY",
        "CLAUDE_CODE_OAUTH_TOKEN",
        "CLAUDE_CODE_USE_BEDROCK",
        "CLAUDE_CODE_USE_VERTEX",
        "CLAUDE_CODE_USE_FOUNDRY",
        "CLAUDE_CONFIG_DIR",
        "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC",
        "DISABLE_AUTOUPDATER",
    ];
    !environment.is_empty()
        && environment.len() <= KEYS.len()
        && environment.iter().all(|(key, value)| {
            KEYS.contains(&key.as_str())
                && !value.contains('\0')
                && value.len() <= 8192
                && !value.chars().any(char::is_control)
        })
        && environment
            .get("ANTHROPIC_BASE_URL")
            .is_some_and(|value| value.starts_with("http://127.0.0.1:"))
        && environment
            .get("ANTHROPIC_AUTH_TOKEN")
            .is_some_and(|value| {
                value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
            })
}

const PREPARE_SCRIPT: &str = r#"
import json,os,pathlib,shutil,subprocess,sys
def out(value): print(json.dumps(value,separators=(',',':')))
try:
 p=json.loads(sys.stdin.readline()); token=p['workspace']; port=int(p['webdavPort']); chrome=int(p['chromePort']); password=p['webdavPassword']
 if not token.isalnum() or len(token)!=64 or not 1<=port<=65535 or not 1<=chrome<=65535: raise ValueError()
 if not shutil.which('mount.davfs') or not pathlib.Path('/dev/fuse').exists(): out({'error':'davfsMissing'}); sys.exit(0)
 if not shutil.which('claude'): out({'error':'claudeMissing'}); sys.exit(0)
 home=pathlib.Path.home(); base=home/'.remoteai'/'cli-gui'; root=base/'workspaces'/token[:24]; state=base/'sessions'/token[:24]
 for path in (home/'.remoteai',base,base/'workspaces',base/'sessions',root,state):
  if path.is_symlink(): out({'error':'unsafePath'}); sys.exit(0)
 for path in (home/'.remoteai',base,base/'workspaces',base/'sessions',root,state):
  path.mkdir(mode=0o700,parents=True,exist_ok=True); os.chmod(path,0o700)
 if not root.is_dir() or not state.is_dir() or os.path.ismount(str(root)): out({'error':'unsafePath'}); sys.exit(0)
 url='http://127.0.0.1:'+str(port)+'/m0/'
 secrets=state/'secrets'; config=state/'davfs2.conf'; mcp=state/'mcp.json'; claude=state/'claude'
 claude.mkdir(mode=0o700,exist_ok=True); os.chmod(claude,0o700)
 secrets.write_text(url+' remoteai '+password+'\n'); os.chmod(secrets,0o600)
 config.write_text('use_locks 0\ndelay_upload 0\ndir_refresh 0\nfile_refresh 0\ncache_size 1024\nconnect_timeout 10\nread_timeout 120\nretry 5\nmax_retry 30\nmax_upload_attempts 1000000\nsecrets '+str(secrets)+'\n'); os.chmod(config,0o600)
 script="import os,socket,select,sys\ns=socket.create_connection(('127.0.0.1',int(sys.argv[1])))\nwhile True:\n r,_,_=select.select([s,0],[],[])\n if s in r:\n  b=s.recv(65536)\n  if not b: break\n  v=memoryview(b)\n  while v: v=v[os.write(1,v):]\n if 0 in r:\n  b=os.read(0,65536)\n  if not b: s.shutdown(socket.SHUT_WR); break\n  s.sendall(b)\ns.close()"
 mcp.write_text(json.dumps({'mcpServers':{'remoteaiChrome':{'command':'python3','args':['-u','-c',script,str(chrome)]}}},separators=(',',':'))); os.chmod(mcp,0o600)
 uid=os.getuid(); gid=os.getgid(); command=['mount','-t','davfs',url,str(root),'-o','conf='+str(config)+',uid='+str(uid)+',gid='+str(gid)+',file_mode=0600,dir_mode=0700,exec,nosuid,nodev']
 if os.geteuid()!=0:
  sudo=shutil.which('sudo')
  if not sudo: out({'error':'mountFailed'}); sys.exit(0)
  owner=subprocess.run([sudo,'-n','chown','0:0','--',str(secrets)],input='',text=True,capture_output=True,timeout=15)
  if owner.returncode: out({'error':'mountFailed'}); sys.exit(0)
  command=[sudo,'-n']+command
 result=subprocess.run(command,input='',text=True,capture_output=True,timeout=75)
 if result.returncode or not os.path.ismount(str(root)):
  for path in (secrets,config,mcp):
   try: path.unlink()
   except OSError: pass
  out({'error':'mountFailed'}); sys.exit(0)
 out({'cwd':str(root),'mcpConfig':str(mcp),'configDir':str(claude),'stateDir':str(state)})
except subprocess.TimeoutExpired: out({'error':'mountFailed'})
except Exception: out({'error':'mountFailed'})
"#;

const UNMOUNT_SCRIPT: &str = r#"
import json,os,pathlib,shutil,subprocess,sys
def out(value): print(json.dumps(value,separators=(',',':')))
try:
 p=json.loads(sys.stdin.readline()); token=p['workspace']
 if not token.isalnum() or len(token)!=64: out({'error':'unsafePath'}); sys.exit(0)
 home=pathlib.Path.home(); base=home/'.remoteai'/'cli-gui'; root=base/'workspaces'/token[:24]; state=base/'sessions'/token[:24]
 for path in (home/'.remoteai',base,base/'workspaces',base/'sessions',root,state):
  if path.is_symlink(): out({'error':'unsafePath'}); sys.exit(0)
 if os.path.ismount(str(root)):
  command=['umount',str(root)]
  if os.geteuid()!=0:
   sudo=shutil.which('sudo')
   if not sudo: out({'error':'unmountFailed'}); sys.exit(0)
   command=[sudo,'-n']+command
  result=subprocess.run(command,input='',text=True,capture_output=True,timeout=75)
  if result.returncode or os.path.ismount(str(root)): out({'error':'unmountFailed'}); sys.exit(0)
 for path in (state/'secrets',state/'davfs2.conf',state/'mcp.json',state/'claude-env.json',state/'claude-env.json.tmp',state/'claude/claude-stderr.log'):
  try: path.unlink()
  except FileNotFoundError: pass
  except OSError: out({'error':'unmountFailed'}); sys.exit(0)
 for path in (state/'claude',state,root,base/'sessions',base/'workspaces',base,home/'.remoteai'):
  try: path.rmdir()
  except OSError: pass
 out({'ok':True})
except subprocess.TimeoutExpired: out({'error':'unmountFailed'})
except Exception: out({'error':'unmountFailed'})
"#;

const CONFIGURE_SCRIPT: &str = r#"
import json,os,pathlib,sys
def out(value): print(json.dumps(value,separators=(',',':')))
try:
 p=json.loads(sys.stdin.readline()); token=p['workspace']; env=p['environment']
 if not token.isalnum() or len(token)!=64 or not isinstance(env,dict) or not 1<=len(env)<=10: out({'error':'unsafePath'}); sys.exit(0)
 home=pathlib.Path.home(); base=home/'.remoteai'/'cli-gui'; state=base/'sessions'/token[:24]
 for path in (home/'.remoteai',base,base/'sessions',state,state/'claude'):
  if path.is_symlink(): out({'error':'unsafePath'}); sys.exit(0)
 allowed={'ANTHROPIC_BASE_URL','ANTHROPIC_AUTH_TOKEN','ANTHROPIC_API_KEY','CLAUDE_CODE_OAUTH_TOKEN','CLAUDE_CODE_USE_BEDROCK','CLAUDE_CODE_USE_VERTEX','CLAUDE_CODE_USE_FOUNDRY','CLAUDE_CONFIG_DIR','CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC','DISABLE_AUTOUPDATER'}
 if any(not isinstance(k,str) or k not in allowed or not isinstance(v,str) or len(v)>8192 or '\x00' in v for k,v in env.items()): out({'error':'unsafePath'}); sys.exit(0)
 path=state/'claude-env.json'; tmp=state/'claude-env.json.tmp'
 tmp.write_text(json.dumps(env,separators=(',',':'))); os.chmod(tmp,0o600); os.replace(tmp,path); os.chmod(path,0o600)
 out({'ok':True})
except Exception: out({'error':'mountFailed'})
"#;

const CLAUDE_LAUNCH_SCRIPT: &str = r#"
import json,os,sys
mcp=sys.argv[1]; env_file=sys.argv[2]; args=sys.argv[4:]
with open(env_file,encoding='utf-8') as file: env=json.load(file)
os.execvpe('claude',['claude','--mcp-config',mcp,*args],{**os.environ,**env})
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bridge_tokens_are_compared_without_accepting_prefixes() {
        assert!(constant_time_equal("token", "token"));
        assert!(!constant_time_equal("token", "tok"));
        assert!(!constant_time_equal("token", "Token"));
    }

    #[test]
    fn shell_arguments_are_quoted_as_single_values() {
        assert_eq!(shell_quote("safe path"), "'safe path'");
        assert_eq!(
            shell_quote("a'; touch /tmp/x; #"),
            "'a'\"'\"'; touch /tmp/x; #'"
        );
    }

    /// `python3 -c <script> <mcp> <env> -- <args>` puts `-c` in argv[0], so the
    /// launcher must read its own inputs from argv[1..] and forward args from argv[4..].
    /// A regression here silently launched Claude with the MCP config as its environment.
    #[test]
    fn claude_launcher_reads_its_inputs_past_the_dash_c_argument() {
        let python = std::process::Command::new("python3")
            .arg("--version")
            .output();
        if python.is_err() || !python.as_ref().is_ok_and(|output| output.status.success()) {
            // The launcher itself always runs on the remote Linux host; Windows CI may
            // lack python3 and must not fail because of that.
            return;
        }
        let script = CLAUDE_LAUNCH_SCRIPT.replace(
            "os.execvpe('claude',['claude','--mcp-config',mcp,*args],{**os.environ,**env})",
            "print(json.dumps({'mcp':mcp,'env':env,'args':args}))",
        );
        assert_ne!(
            script, CLAUDE_LAUNCH_SCRIPT,
            "launcher exec line moved; update this test"
        );
        let dir = std::env::temp_dir().join(format!("remoteai-launcher-{}", random_token()));
        std::fs::create_dir_all(&dir).unwrap();
        let env_file = dir.join("claude-env.json");
        std::fs::write(
            &env_file,
            r#"{"ANTHROPIC_BASE_URL":"http://127.0.0.1:43121"}"#,
        )
        .unwrap();
        let output = std::process::Command::new("python3")
            .arg("-c")
            .arg(&script)
            .arg("/remote/mcp.json")
            .arg(&env_file)
            .arg("--")
            .arg("--output-format")
            .arg("stream-json")
            .output()
            .expect("python3 should run the Claude launcher");
        let _ = std::fs::remove_dir_all(&dir);
        assert!(
            output.status.success(),
            "launcher failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let value: Value =
            serde_json::from_slice(&output.stdout).expect("launcher should print JSON");
        assert_eq!(value["mcp"], "/remote/mcp.json");
        assert_eq!(value["env"]["ANTHROPIC_BASE_URL"], "http://127.0.0.1:43121");
        assert_eq!(
            value["args"],
            serde_json::json!(["--output-format", "stream-json"])
        );
    }
}
