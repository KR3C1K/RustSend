//! Minimal LocalSend GUI prototype written in Rust on top of the `localsend` core crate.
//! It is deliberately standalone: no files in the LocalSend repository are modified.

use eframe::egui;
use localsend::crypto::cert::{fingerprint_from_cert_der, generate_self_signed};
use localsend::discovery::{
    self, DeviceIdentity, DiscoveryConfig, DiscoveryEvent, DiscoveryHandle,
    DEFAULT_DISCOVERY_TIMEOUT,
};
use localsend::http::client::v2::LsHttpClientV2;
use localsend::http::client::{LsHttpClient, LsHttpClientVersion};
use localsend::http::dto::{PrepareUploadRequestDto, RegisterDto};
use localsend::http::dto_v2::{PrepareUploadRequestDtoV2, RegisterDtoV2};
use localsend::http::server::common::save::FileUploadTarget;
use localsend::http::server::v2::{PrepareUploadDecisionV2, ServerEventV2};
use localsend::http::server::web::{WebConfig, WebMode};
use localsend::http::server::{ServerConfigV2, ServerHandle, TlsConfig, start_with_port};
use localsend::http::state::ClientInfo;
use localsend::model::discovery::{DeviceType, ProtocolType, PROTOCOL_VERSION_V2};
use localsend::model::transfer::{FileContent, FileDto, FileMetadata};
use localsend::multicast::{
    MulticastDevice, DEFAULT_MULTICAST_GROUP, DEFAULT_MULTICAST_GROUP_V6, DEFAULT_PORT,
};
use localsend::util::interface::InterfaceFilter;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use ksni::blocking::TrayMethods;
use ksni::menu::StandardItem;
use tokio::runtime::Runtime;
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use serde::{Deserialize, Serialize};

const PORT: u16 = 53317;

/// Config directory for the persistent device identity. Existing files from
/// the earlier prototype name are migrated once so the fingerprint is kept.
fn config_dir() -> std::path::PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".config")))
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    let new_dir = base.join("rustsend");
    let old_dir = base.join("localsend-rust-gui");
    if !new_dir.exists() && old_dir.exists() {
        let _ = std::fs::create_dir_all(&new_dir);
        for name in ["identity.pem", "settings.json"] {
            let from = old_dir.join(name);
            let to = new_dir.join(name);
            if from.exists() && !to.exists() {
                let _ = std::fs::copy(from, to);
            }
        }
    }
    new_dir
}

/// The original LocalSend logo, embedded from the project's assets.
const LOGO_256: &[u8] = include_bytes!("../assets/icon-256.png");
const LOGO_32: &[u8] = include_bytes!("../assets/icon-32.png");

fn app_icon(color: &str) -> egui::IconData {
    let image = tint_icon(LOGO_256, color);
    egui::IconData {
        rgba: image.as_raw().clone(),
        width: image.width(),
        height: image.height(),
    }
}

fn tray_icon(color: &str) -> ksni::Icon {
    let image = tint_icon(LOGO_32, color);
    let mut data = image.as_raw().clone();
    for pixel in data.chunks_exact_mut(4) {
        pixel.rotate_right(1); // RGBA -> ARGB (network byte order)
    }
    ksni::Icon {
        width: image.width() as i32,
        height: image.height() as i32,
        data,
    }
}

/// Native StatusNotifierItem: works in KDE Plasma's system tray, unlike
/// libayatana-appindicator.
struct RustSendTray {
    show: Arc<AtomicBool>,
    quit: Arc<AtomicBool>,
    color: Arc<Mutex<String>>,
}

impl ksni::Tray for RustSendTray {
    fn id(&self) -> String {
        "rustsend".to_string()
    }

    fn title(&self) -> String {
        "RustSend".to_string()
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        let color = self.color.lock().unwrap().clone();
        vec![tray_icon(&color)]
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip {
            title: "RustSend".to_string(),
            description: "Kliknij, aby pokazać okno".to_string(),
            ..Default::default()
        }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        self.show.store(true, Ordering::Relaxed);
    }

    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        let show = self.show.clone();
        let quit = self.quit.clone();
        vec![
            StandardItem {
                label: "Pokaż okno".to_string(),
                activate: Box::new(move |this: &mut Self| {
                    show.store(true, Ordering::Relaxed);
                    let _ = &this;
                }),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Zakończ".to_string(),
                activate: Box::new(move |this: &mut Self| {
                    quit.store(true, Ordering::Relaxed);
                    let _ = &this;
                }),
                ..Default::default()
            }
            .into(),
        ]
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
struct Settings {
    alias: String,
    save_dir: String,
    quick_save: bool,
    require_pin: bool,
    pin: String,
    web_receive: bool,
    auto_finish: bool,
    save_history: bool,
    favorites: Vec<String>,
    favorites_only: bool,
    theme: String,
    color: String,
    icon_color: String,
    language: String,
    animations: bool,
    minimize_to_tray: bool,
    history: Vec<HistoryEntry>,
}

#[derive(Clone, Serialize, Deserialize)]
struct HistoryEntry {
    name: String,
    time: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            alias: "Rust-GUI".to_string(),
            save_dir: "/tmp/localsend-rust-gui-received".to_string(),
            quick_save: false,
            require_pin: false,
            pin: "1234".to_string(),
            web_receive: false,
            auto_finish: false,
            save_history: true,
            favorites: Vec::new(),
            favorites_only: false,
            theme: "System".to_string(),
            color: "RustSend".to_string(),
            icon_color: "LocalSend".to_string(),
            language: "System".to_string(),
            animations: false,
            minimize_to_tray: true,
            history: Vec::new(),
        }
    }
}

impl Settings {
    fn load() -> Self {
        let path = config_dir().join("settings.json");
        std::fs::read_to_string(path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    fn save(&self) {
        let path = config_dir().join("settings.json");
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(text) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(path, text);
        }
    }
}

/// Loads the self-signed certificate from disk, generating and persisting a new
/// one on the first run. Keeping the private key keeps the fingerprint stable
/// across restarts, exactly like the CLI `identity.pem`.
fn load_identity(alias: String) -> anyhow::Result<Identity> {
    let path = config_dir().join("identity.pem");
    if let Ok(text) = std::fs::read_to_string(&path) {
        let blocks = pem::parse_many(&text)?;
        let cert = blocks
            .iter()
            .find(|b| b.tag() == "CERTIFICATE")
            .ok_or_else(|| anyhow::anyhow!("missing CERTIFICATE in identity.pem"))?;
        let key = blocks
            .iter()
            .find(|b| b.tag().ends_with("PRIVATE KEY"))
            .ok_or_else(|| anyhow::anyhow!("missing PRIVATE KEY in identity.pem"))?;
        return Ok(Identity {
            alias,
            cert_pem: pem::encode(cert),
            key_pem: pem::encode(key),
            fingerprint: fingerprint_from_cert_der(cert.contents()),
        });
    }

    let cert = generate_self_signed()?;
    std::fs::create_dir_all(path.parent().expect("config path has a parent"))?;
    let contents = format!("{}{}", cert.certificate_pem, cert.private_key_pem);
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)?;
        file.write_all(contents.as_bytes())?;
    }
    #[cfg(not(unix))]
    std::fs::write(&path, contents)?;
    Ok(Identity::from_cert(alias, cert))
}

struct Identity {
    alias: String,
    cert_pem: String,
    key_pem: String,
    fingerprint: String,
}

impl Identity {
    fn from_cert(alias: String, cert: localsend::crypto::cert::SelfSignedCert) -> Self {
        Self {
            alias,
            cert_pem: cert.certificate_pem,
            key_pem: cert.private_key_pem,
            fingerprint: cert.fingerprint,
        }
    }

    fn tls_config(&self) -> TlsConfig {
        TlsConfig {
            cert: self.cert_pem.clone(),
            private_key: self.key_pem.clone(),
        }
    }

    fn client_info(&self) -> ClientInfo {
        ClientInfo {
            alias: self.alias.clone(),
            version: PROTOCOL_VERSION_V2.to_string(),
            device_model: Some("Rust GUI prototype".to_string()),
            device_type: Some(DeviceType::Desktop),
            token: self.fingerprint.clone(),
        }
    }

    fn register_dto(&self) -> RegisterDtoV2 {
        RegisterDtoV2 {
            alias: self.alias.clone(),
            version: PROTOCOL_VERSION_V2.to_string(),
            device_model: Some("Rust GUI prototype".to_string()),
            device_type: Some(DeviceType::Desktop),
            fingerprint: self.fingerprint.clone(),
            port: PORT,
            protocol: ProtocolType::Https,
            download: false,
        }
    }

    /// Generic register DTO used by the client wrapper (converted to v2 internally).
    fn register_dto_v3(&self) -> RegisterDto {
        RegisterDto {
            alias: self.alias.clone(),
            version: PROTOCOL_VERSION_V2.to_string(),
            device_model: Some("Rust GUI prototype".to_string()),
            device_type: Some(DeviceType::Desktop),
            token: self.fingerprint.clone(),
            port: PORT,
            protocol: ProtocolType::Https,
            has_web_interface: false,
        }
    }

    fn multicast_device(&self) -> MulticastDevice {
        MulticastDevice {
            alias: self.alias.clone(),
            version: PROTOCOL_VERSION_V2.to_string(),
            device_model: Some("Rust GUI prototype".to_string()),
            device_type: Some(DeviceType::Desktop),
            fingerprint: self.fingerprint.clone(),
            port: PORT,
            protocol: ProtocolType::Https,
            download: false,
        }
    }
}

#[derive(Clone)]
struct DeviceRow {
    alias: String,
    host: String,
    port: u16,
    protocol: ProtocolType,
    fingerprint: String,
    model: Option<String>,
}

impl DeviceRow {
    fn label(&self) -> String {
        format!("{}  —  {}:{}  [{}]", self.alias, self.host, self.port, self.protocol_str())
    }

    fn protocol_str(&self) -> &'static str {
        match self.protocol {
            ProtocolType::Https => "HTTPS",
            ProtocolType::Http => "HTTP",
        }
    }
}

struct PendingRequest {
    alias: String,
    count: usize,
    ids: HashSet<String>,
    decision_tx: oneshot::Sender<PrepareUploadDecisionV2>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Receive,
    Send,
    Settings,
}

enum Ready {
    Ok {
        identity: Arc<Identity>,
        server: ServerHandle,
        discovery: Arc<DiscoveryHandle>,
        addresses: Vec<String>,
        multicast_error: Option<String>,
    },
    Err(String),
}

/// Tray icon with "show window" and "quit" entries. The original LocalSend
/// logo is used for both the window and the tray.
fn build_tray(
    show: &Arc<AtomicBool>,
    quit: &Arc<AtomicBool>,
    color: &Arc<Mutex<String>>,
) -> Option<ksni::blocking::Handle<RustSendTray>> {
    RustSendTray {
        show: show.clone(),
        quit: quit.clone(),
        color: color.clone(),
    }
    .spawn()
    .ok()
}

struct App {
    rt: Arc<Runtime>,
    log_tx: mpsc::UnboundedSender<String>,
    log_rx: mpsc::UnboundedReceiver<String>,
    control_tx: mpsc::UnboundedSender<Ready>,
    control_rx: mpsc::UnboundedReceiver<Ready>,

    identity: Option<Arc<Identity>>,
    server: Option<ServerHandle>,
    server_stop: Option<oneshot::Sender<()>>,
    server_rx: Option<mpsc::Receiver<ServerEventV2>>,
    discovery: Option<Arc<DiscoveryHandle>>,
    discovery_stop: Option<oneshot::Sender<()>>,
    discovery_rx: Option<mpsc::Receiver<DiscoveryEvent>>,

    addresses: Vec<String>,
    devices: Vec<DeviceRow>,
    selected: Option<usize>,
    log_lines: Vec<String>,
    message: String,
    alias_edit: String,
    settings: Settings,
    files_to_send: Vec<PathBuf>,
    send_progress: Arc<AtomicU64>,
    send_total: u64,
    receive_progress: Arc<AtomicU64>,
    receive_total: u64,
    pending: Option<PendingRequest>,
    running: bool,
    exiting: bool,
    page: Page,
    show_requested: Arc<AtomicBool>,
    quit_requested: Arc<AtomicBool>,
    _tray: Option<ksni::blocking::Handle<RustSendTray>>,
    icon_color: Arc<Mutex<String>>,
    icon_texture: Option<egui::TextureHandle>,
    icon_texture_color: Option<String>,
}

impl App {
    fn new(rt: Arc<Runtime>) -> Self {
        let (log_tx, log_rx) = mpsc::unbounded_channel();
        let (control_tx, control_rx) = mpsc::unbounded_channel();
        let show_requested = Arc::new(AtomicBool::new(false));
        let quit_requested = Arc::new(AtomicBool::new(false));
        let settings = Settings::load();
        let icon_color = Arc::new(Mutex::new(settings.icon_color.clone()));
        // No tray service when the feature is turned off.
        let tray = if settings.minimize_to_tray {
            build_tray(&show_requested, &quit_requested, &icon_color)
        } else {
            None
        };
        let mut app = Self {
            rt,
            log_tx,
            log_rx,
            control_tx,
            control_rx,
            identity: None,
            server: None,
            server_stop: None,
            server_rx: None,
            discovery: None,
            discovery_stop: None,
            discovery_rx: None,
            addresses: Vec::new(),
            devices: Vec::new(),
            selected: None,
            log_lines: Vec::new(),
            message: "Hello from Rust!".to_string(),
            alias_edit: settings.alias.clone(),
            settings,
            files_to_send: Vec::new(),
            send_progress: Arc::new(AtomicU64::new(0)),
            send_total: 0,
            receive_progress: Arc::new(AtomicU64::new(0)),
            receive_total: 0,
            pending: None,
            running: false,
            exiting: false,
            page: Page::Send,
            show_requested,
            quit_requested,
            _tray: tray,
            icon_color,
            icon_texture: None,
            icon_texture_color: None,
        };
        // Start the server and discovery immediately, without a manual click.
        app.start();
        app
    }

    fn log(&self, text: impl Into<String>) {
        let _ = self.log_tx.send(text.into());
    }

    /// Applies the edited device alias. The certificate is reloaded from disk,
    /// so the fingerprint stays the same; the server is restarted to announce
    /// the new name over HTTPS and multicast.
    fn apply_alias(&mut self) {
        let alias = self.alias_edit.trim().to_string();
        if alias.is_empty() {
            self.alias_edit = self.settings.alias.clone();
            self.log("Nazwa urządzenia nie może być pusta");
            return;
        }
        if alias == self.settings.alias {
            return;
        }
        self.settings.alias = alias.clone();
        self.settings.save();
        let was_running = self.running;
        if was_running {
            self.shutdown();
        }
        self.identity = None;
        if was_running {
            self.start();
        }
        self.log(format!("Nazwa urządzenia: {alias}"));
    }

    fn start(&mut self) {
        let (event_tx, server_rx) = mpsc::channel::<ServerEventV2>(16);
        let (discovery_tx, discovery_rx) = mpsc::channel::<DiscoveryEvent>(16);
        let (server_stop_tx, server_stop_rx) = oneshot::channel::<()>();
        let (discovery_stop_tx, discovery_stop_rx) = oneshot::channel::<()>();
        self.server_rx = Some(server_rx);
        self.discovery_rx = Some(discovery_rx);
        self.server_stop = Some(server_stop_tx);
        self.discovery_stop = Some(discovery_stop_tx);

        let control_tx = self.control_tx.clone();
        let log_tx = self.log_tx.clone();
        let alias = self.settings.alias.clone();
        let pin = if self.settings.require_pin {
            Some(self.settings.pin.clone())
        } else {
            None
        };
        let web_mode = if self.settings.web_receive {
            WebMode::Upload
        } else {
            WebMode::Disabled
        };
        self.rt.spawn(async move {
            let identity = match load_identity(alias) {
                Ok(identity) => Arc::new(identity),
                Err(err) => {
                    let _ = control_tx.send(Ready::Err(format!("Identity: {err:#}")));
                    return;
                }
            };

            let server = match start_with_port(
                PORT,
                Some(identity.tls_config()),
                identity.client_info(),
                None,
                Some(ServerConfigV2 {
                    pin,
                    verify_checksums: true,
                    event_tx,
                }),
                WebConfig {
                    mode: web_mode,
                    ..Default::default()
                },
                server_stop_rx,
            )
            .await
            {
                Ok(server) => server,
                Err(err) => {
                    let _ = control_tx.send(Ready::Err(format!("Server: {err:#}")));
                    return;
                }
            };
            let addresses = server
                .local_addresses()
                .into_iter()
                .map(|addr| format!("https://{addr}"))
                .collect();
            let _ = log_tx.send(format!(
                "Identity fingerprint: {}",
                identity.fingerprint
            ));

            let discovery = discovery::start(
                DiscoveryConfig {
                    group: DEFAULT_MULTICAST_GROUP,
                    group_v6: Some(DEFAULT_MULTICAST_GROUP_V6),
                    port: DEFAULT_PORT,
                    interface_filter: InterfaceFilter::default(),
                    device: identity.multicast_device(),
                    identity: DeviceIdentity {
                        cert_pem: identity.cert_pem.clone(),
                        private_key_pem: identity.key_pem.clone(),
                    },
                    timeout: DEFAULT_DISCOVERY_TIMEOUT,
                    event_tx: Some(discovery_tx),
                },
                discovery_stop_rx,
            )
            .await;
            let multicast_error = discovery.multicast_error().map(|e| e.to_string());
            discovery.announce().await;

            let _ = control_tx.send(Ready::Ok {
                identity,
                server,
                discovery: Arc::new(discovery),
                addresses,
                multicast_error,
            });
        });
    }

    /// Stops both background services and waits briefly for their ports to be
    /// released. Called by the Stop button and again on application exit.
    fn shutdown(&mut self) {
        if let Some(tx) = self.server_stop.take() {
            let _ = tx.send(());
        }
        if let Some(tx) = self.discovery_stop.take() {
            let _ = tx.send(());
        }
        if let Some(server) = self.server.take() {
            let rt = self.rt.clone();
            let _ = rt.block_on(async {
                tokio::time::timeout(std::time::Duration::from_secs(2), server.wait_stopped())
                    .await
            });
        }
        if let Some(discovery) = self.discovery.take() {
            let rt = self.rt.clone();
            let _ = rt.block_on(async {
                tokio::time::timeout(std::time::Duration::from_secs(2), discovery.wait_stopped())
                    .await
            });
        }
        self.running = false;
        self.log("Server i discovery zatrzymane");
    }

    fn answer_pending(&mut self, accept: bool) {
        if let Some(request) = self.pending.take() {
            let decision = if accept {
                self.log(format!("Zaakceptowano przesyłkę od {}", request.alias));
                PrepareUploadDecisionV2::Accept(request.ids)
            } else {
                self.log(format!("Odrzucono przesyłkę od {}", request.alias));
                PrepareUploadDecisionV2::Decline
            };
            let _ = request.decision_tx.send(decision);
        }
    }

    fn refresh_devices(&mut self) {
        let Some(discovery) = &self.discovery else { return };
        let mut rows = Vec::new();
        for device in discovery.devices() {
            if !device.confirmed {
                continue;
            }
            let Some(http) = device.get_best_channel().and_then(|c| c.http()) else {
                continue;
            };
            rows.push(DeviceRow {
                alias: device.device.alias.clone(),
                host: http.host.clone(),
                port: http.port,
                protocol: http.protocol.clone(),
                fingerprint: device.device.fingerprint.clone(),
                model: device.device.device_model.clone(),
            });
        }
        self.devices = rows;
        if self.selected.is_some_and(|i| i >= self.devices.len()) {
            self.selected = None;
        }
    }

    fn handle_server_event(&mut self, event: ServerEventV2) {
        match event {
            ServerEventV2::Register { info, .. } => {
                self.log(format!("Zarejestrowano: {}", info.alias));
            }
            ServerEventV2::PrepareUpload {
                session_id,
                info,
                files,
                decision_tx,
                sender_fingerprint,
                ..
            } => {
                let accepted: HashSet<String> = files.keys().cloned().collect();
                let trusted = sender_fingerprint
                    .as_ref()
                    .is_some_and(|fp| self.settings.favorites.contains(fp));
                if self.settings.quick_save || trusted {
                    self.log(format!(
                        "Przesyłka od {} ({} plików) — Quick Save",
                        info.alias,
                        files.len()
                    ));
                    let _ = decision_tx.send(PrepareUploadDecisionV2::Accept(accepted));
                } else {
                    self.log(format!("Przychodząca przesyłka od {}", info.alias));
                    // A new request replaces an unanswered one; dropping the old
                    // decision sender declines it.
                    self.pending = Some(PendingRequest {
                        alias: info.alias,
                        count: accepted.len(),
                        ids: accepted,
                        decision_tx,
                    });
                }
                let _ = &session_id;
            }
            ServerEventV2::FileUpload {
                file,
                target_tx,
                session_id,
                ..
            } => {
                let safe_name: String = file
                    .file_name
                    .chars()
                    .map(|c| if c == '/' || c == '\\' { '_' } else { c })
                    .collect();
                let dir = PathBuf::from(&self.settings.save_dir);
                if let Err(err) = std::fs::create_dir_all(&dir) {
                    self.log(format!("Nie można utworzyć katalogu odbioru: {err}"));
                }
                let path = dir.join(safe_name);
                self.log(format!(
                    "Zapisuję {} (sesja {}) -> {}",
                    file.file_name,
                    &session_id[..session_id.len().min(8)],
                    path.display()
                ));
                self.receive_total = file.size;
                let receive_progress = Arc::new(AtomicU64::new(0));
                self.receive_progress = receive_progress.clone();
                let (progress_tx, mut progress_rx) = mpsc::channel::<u64>(8);
                let (result_tx, result_rx) = oneshot::channel();
                let _ = target_tx.send(FileUploadTarget::Path {
                    path: path.clone(),
                    result_tx,
                    progress_tx: Some(progress_tx),
                });
                let progress_updater = receive_progress.clone();
                self.rt.spawn(async move {
                    while let Some(bytes) = progress_rx.recv().await {
                        progress_updater.store(bytes, Ordering::Relaxed);
                    }
                });
                let log_tx = self.log_tx.clone();
                let path_for_log = path.clone();
                let file_name = file.file_name.clone();
                self.rt.spawn(async move {
                    match result_rx.await {
                        Ok(Ok(())) => {
                            let _ = log_tx.send(format!("__history__:{file_name}"));
                            let _ = log_tx.send(format!("Zapisano: {}", path_for_log.display()));
                        }
                        Ok(Err(err)) => {
                            let _ = log_tx.send(format!("Błąd zapisu {}: {err}", path_for_log.display()));
                        }
                        Err(_) => {
                            let _ = log_tx.send("Serwer nie przesłał wyniku zapisu".to_string());
                        }
                    }
                });
            }
            ServerEventV2::SessionEnd { session_id, reason } => {
                self.log(format!("Sesja {} zakończona: {reason:?}", &session_id[..8.min(session_id.len())]));
            }
            other => self.log(format!("Zdarzenie serwera: {other:?}")),
        }
    }

    fn send_message(&mut self) {
        let Some(identity) = self.identity.clone() else {
            self.log("Najpierw uruchom serwer");
            return;
        };
        let Some(index) = self.selected else {
            self.log("Wybierz urządzenie z listy");
            return;
        };
        let Some(device) = self.devices.get(index).cloned() else {
            self.log("Nieprawidłowe urządzenie");
            return;
        };
        let text = self.message.clone();
        if text.is_empty() {
            self.log("Wiadomość jest pusta");
            return;
        }
        let log_tx = self.log_tx.clone();
        self.rt.spawn(async move {
            let client = LsHttpClientV2::try_new(
                &identity.key_pem,
                &identity.cert_pem,
                Some(device.fingerprint.clone()),
                None,
            );
            let client = match client {
                Ok(client) => client,
                Err(err) => {
                    let _ = log_tx.send(format!("Błąd klienta: {err}"));
                    return;
                }
            };
            let id = Uuid::new_v4().to_string();
            let file = FileDto {
                id: id.clone(),
                file_name: format!("{id}.txt"),
                size: text.len() as u64,
                file_type: "text/plain".to_string(),
                sha256: None,
                preview: Some(text),
                metadata: None,
            };
            let payload = PrepareUploadRequestDtoV2 {
                info: identity.register_dto(),
                files: HashMap::from([(id, file)]),
            };
            match client
                .prepare_upload(
                    ProtocolType::Https,
                    &device.host,
                    device.port,
                    None,
                    payload,
                    None,
                    CancellationToken::new(),
                )
                .await
            {
                Ok(result) if result.response.is_none() => {
                    let _ = log_tx.send(format!("Wiadomość wysłana do {}", device.alias));
                }
                Ok(result) => {
                    let _ = log_tx.send(format!(
                        "Odbiorca przyjął pliki zamiast wiadomości: {:?}",
                        result.response.map(|r| r.files.len())
                    ));
                }
                Err(err) => {
                    let _ = log_tx.send(format!("Błąd wysyłania do {}: {err}", device.alias));
                }
            }
        });
    }

    /// A click on a device card sends immediately: files if any are staged,
    /// otherwise the text message.
    fn send_to(&mut self, index: usize) {
        self.selected = Some(index);
        if self.files_to_send.is_empty() {
            self.send_message();
        } else {
            self.send_files();
        }
    }

    /// Sends the selected files/directories (flattened to file paths) to the
    /// selected device using the v2 prepare-upload + upload flow.
    fn send_files(&mut self) {
        let Some(identity) = self.identity.clone() else {
            self.log("Najpierw uruchom serwer");
            return;
        };
        let Some(index) = self.selected else {
            self.log("Wybierz urządzenie z listy");
            return;
        };
        let Some(device) = self.devices.get(index).cloned() else {
            self.log("Wybierz urządzenie z listy");
            return;
        };
        let paths = std::mem::take(&mut self.files_to_send);
        if paths.is_empty() {
            self.log("Najpierw wybierz pliki");
            return;
        }
        self.send_total = paths
            .iter()
            .filter_map(|path| std::fs::metadata(path).ok().map(|m| m.len()))
            .sum();
        self.send_progress = Arc::new(AtomicU64::new(0));
        let progress = self.send_progress.clone();
        let log_tx = self.log_tx.clone();
        self.rt.spawn(async move {
            let client = match LsHttpClient::new(
                &identity.key_pem,
                &identity.cert_pem,
                LsHttpClientVersion::V2,
                Some(device.fingerprint.clone()),
                None,
            ) {
                Ok(client) => client,
                Err(err) => {
                    let _ = log_tx.send(format!("Błąd klienta: {err}"));
                    return;
                }
            };

            let mut files = HashMap::new();
            let mut sources = HashMap::new();
            for path in paths {
                let id = Uuid::new_v4().to_string();
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "file".to_string());
                let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
                files.insert(
                    id.clone(),
                    FileDto {
                        id: id.clone(),
                        file_name: name,
                        size,
                        file_type: "application/octet-stream".to_string(),
                        sha256: None,
                        preview: None,
                        metadata: FileMetadata::from_path(&path),
                    },
                );
                sources.insert(id, path);
            }

            let payload = PrepareUploadRequestDto {
                info: identity.register_dto_v3(),
                files,
            };
            let prepared = client
                .prepare_upload(
                    ProtocolType::Https,
                    &device.host,
                    device.port,
                    None,
                    payload,
                    None,
                    CancellationToken::new(),
                )
                .await;
            let response = match prepared {
                Ok(result) => result.response,
                Err(err) => {
                    let _ = log_tx.send(format!("Błąd przygotowania: {err}"));
                    return;
                }
            };
            let Some(response) = response else {
                let _ = log_tx.send("Odbiorca odrzucił przesyłkę".to_string());
                return;
            };
            let mut sent = 0usize;
            let mut sent_bytes = 0u64;
            for (file_id, token) in response.files {
                let Some(path) = sources.get(&file_id) else { continue };
                let file_progress = progress.clone();
                let base = sent_bytes;
                match client
                    .upload(
                        ProtocolType::Https,
                        &device.host,
                        device.port,
                        None,
                        &response.session_id,
                        &file_id,
                        &token,
                        FileContent::Path(path.clone()),
                        move |bytes| file_progress.store(base + bytes, Ordering::Relaxed),
                        CancellationToken::new(),
                    )
                    .await
                {
                    Ok(()) => {
                        sent += 1;
                        sent_bytes += std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
                        progress.store(sent_bytes, Ordering::Relaxed);
                    }
                    Err(err) => {
                        let _ = log_tx.send(format!("Błąd wysyłania {}: {err}", path.display()));
                    }
                }
            }
            let _ = log_tx.send(format!("Wysłano {sent} plik(ów) do {}", device.alias));
        });
    }
}

fn main() -> eframe::Result<()> {
    // Core diagnostics go to stderr; enable with RUST_LOG=info (or debug).
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .try_init();
    let rt = Arc::new(Runtime::new().expect("tokio runtime"));
    let icon_color = Settings::load().icon_color;
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("RustSend")
            .with_icon(Arc::new(app_icon(&icon_color)))
            .with_inner_size([900.0, 700.0]),
        ..Default::default()
    };
    eframe::run_native(
        "RustSend",
        options,
        Box::new(move |cc| {
            let mut style = (*cc.egui_ctx.style_of(egui::Theme::Dark)).clone();
            let bg = egui::Color32::from_rgb(18, 24, 24);
            let panel = egui::Color32::from_rgb(24, 34, 34);
            let card = egui::Color32::from_rgb(45, 62, 60);
            let teal = egui::Color32::from_rgb(79, 209, 181);
            style.visuals.dark_mode = true;
            style.visuals.panel_fill = bg;
            style.visuals.window_fill = bg;
            style.visuals.faint_bg_color = panel;
            style.visuals.override_text_color = Some(egui::Color32::from_rgb(232, 240, 238));
            style.visuals.widgets.inactive.bg_fill = card;
            style.visuals.widgets.hovered.bg_fill = egui::Color32::from_rgb(58, 80, 77);
            style.visuals.widgets.active.bg_fill = teal;
            style.visuals.selection.bg_fill = egui::Color32::from_rgb(60, 100, 94);
            style.visuals.hyperlink_color = teal;
            cc.egui_ctx.set_style_of(egui::Theme::Dark, style);
            Ok(Box::new(App::new(rt.clone())))
        }),
    )
}

/// Small vector monitor icon used on device cards.
fn monitor_icon(ui: &mut egui::Ui) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(34.0, 30.0), egui::Sense::hover());
    let stroke = egui::Stroke::new(2.0, egui::Color32::from_rgb(79, 209, 181));
    let screen = egui::Rect::from_center_size(
        egui::pos2(rect.center().x, rect.top() + 11.0),
        egui::vec2(30.0, 20.0),
    );
    ui.painter().rect_stroke(screen, 3.0, stroke, egui::StrokeKind::Inside);
    ui.painter().line_segment(
        [
            egui::pos2(rect.center().x, screen.bottom()),
            egui::pos2(rect.center().x, screen.bottom() + 5.0),
        ],
        stroke,
    );
    ui.painter().line_segment(
        [
            egui::pos2(rect.center().x - 9.0, screen.bottom() + 5.0),
            egui::pos2(rect.center().x + 9.0, screen.bottom() + 5.0),
        ],
        stroke,
    );
}

/// Palette for the icon color setting.
fn color_rgb(name: &str) -> (u8, u8, u8) {
    match name {
        "White" => (255, 255, 255),
        "Blue" => (59, 130, 246),
        "Red" => (239, 68, 68),
        "Yellow" => (234, 179, 8),
        "Green" => (34, 197, 94),
        _ => (18, 165, 148), // LocalSend teal
    }
}

fn tint_icon(bytes: &[u8], color: &str) -> image::RgbaImage {
    let mut image = image::load_from_memory(bytes)
        .expect("RustSend icon")
        .to_rgba8();
    let (r, g, b) = color_rgb(color);
    for pixel in image.pixels_mut() {
        let a = pixel[3] as u32;
        pixel[0] = (r as u32 * a / 255) as u8;
        pixel[1] = (g as u32 * a / 255) as u8;
        pixel[2] = (b as u32 * a / 255) as u8;
    }
    image
}

/// Minimal i18n for the prototype UI.
fn tr(lang: &str, en: &'static str, pl: &'static str) -> &'static str {
    if lang == "Polski" { pl } else { en }
}

/// Dashed square outline in the RustSend icon style.
fn dashed_rect(painter: &egui::Painter, rect: egui::Rect, stroke: egui::Stroke, dash: f32, gap: f32) {
    let edges = [
        (
            egui::pos2(rect.left(), rect.top()),
            egui::pos2(rect.right(), rect.top()),
            true,
        ),
        (
            egui::pos2(rect.left(), rect.bottom()),
            egui::pos2(rect.right(), rect.bottom()),
            true,
        ),
        (
            egui::pos2(rect.left(), rect.top()),
            egui::pos2(rect.left(), rect.bottom()),
            false,
        ),
        (
            egui::pos2(rect.right(), rect.top()),
            egui::pos2(rect.right(), rect.bottom()),
            false,
        ),
    ];
    for (start, end, horizontal) in edges {
        let mut p = if horizontal { start.x } else { start.y };
        let end_value = if horizontal { end.x } else { end.y };
        while p < end_value {
            let e = (p + dash).min(end_value);
            let (a, b) = if horizontal {
                (egui::pos2(p, start.y), egui::pos2(e, start.y))
            } else {
                (egui::pos2(start.x, p), egui::pos2(start.x, e))
            };
            painter.line_segment([a, b], stroke);
            p += dash + gap;
        }
    }
}

/// The RustSend mark: dashed square around a filled rounded square.
fn rustsend_mark(painter: &egui::Painter, center: egui::Pos2, outer: f32, color: egui::Color32) {
    let stroke = egui::Stroke::new(2.0, color);
    let outer_rect = egui::Rect::from_center_size(center, egui::vec2(outer, outer));
    dashed_rect(painter, outer_rect, stroke, outer * 0.11, outer * 0.07);
    let inner = outer * 0.58;
    let inner_rect = egui::Rect::from_center_size(center, egui::vec2(inner, inner));
    painter.add(egui::Shape::rect_filled(inner_rect, inner * 0.16, color));
}

#[derive(Clone, Copy)]
enum NavIcon {
    Receive,
    Send,
    Settings,
}

fn nav_button(ui: &mut egui::Ui, icon: NavIcon, label: &str, selected: bool, color: egui::Color32) -> bool {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(190.0, 42.0), egui::Sense::click());
    if selected || response.hovered() {
        ui.painter().add(egui::Shape::rect_filled(
            rect,
            10.0,
            egui::Color32::from_rgb(45, 62, 60),
        ));
    }
    let mark_center = egui::pos2(rect.left() + 17.0, rect.center().y);
    rustsend_mark(ui.painter(), mark_center, 18.0, color);
    // Tiny modifier inside the mark so the three pages stay distinguishable.
    match icon {
        NavIcon::Receive => {}
        NavIcon::Send => {
            ui.painter().line_segment(
                [
                    egui::pos2(mark_center.x - 3.0, mark_center.y + 3.0),
                    egui::pos2(mark_center.x + 3.0, mark_center.y),
                ],
                egui::Stroke::new(1.5, egui::Color32::from_rgb(24, 34, 34)),
            );
        }
        NavIcon::Settings => {
            ui.painter().rect_stroke(
                egui::Rect::from_center_size(mark_center, egui::vec2(5.0, 5.0)),
                1.0,
                egui::Stroke::new(1.5, egui::Color32::from_rgb(24, 34, 34)),
                egui::StrokeKind::Inside,
            );
        }
    }
    ui.painter().text(
        rect.left_center() + egui::vec2(36.0, 0.0),
        egui::Align2::LEFT_CENTER,
        label,
        egui::FontId::proportional(18.0),
        ui.visuals().text_color(),
    );
    response.clicked()
}

/// Visible iOS-style switch with a knob.
fn toggle_switch(ui: &mut egui::Ui, value: &mut bool) -> bool {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(56.0, 28.0), egui::Sense::click());
    if response.clicked() {
        *value = !*value;
    }
    let (bg, knob_x) = if *value {
        (egui::Color32::from_rgb(79, 209, 181), rect.right() - 14.0)
    } else {
        (egui::Color32::from_rgb(70, 84, 82), rect.left() + 14.0)
    };
    ui.painter()
        .add(egui::Shape::rect_filled(rect, 14.0, bg));
    ui.painter().circle_filled(
        egui::pos2(knob_x, rect.center().y),
        10.0,
        egui::Color32::from_rgb(240, 246, 244),
    );
    response.clicked()
}

enum SelectionIcon {
    File,
    Folder,
    Text,
    Paste,
}

/// Card with a hand-drawn vector icon (no emoji/font dependency).
fn selection_card(ui: &mut egui::Ui, icon: SelectionIcon, label: &str) -> bool {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(130.0, 92.0), egui::Sense::click());
    let painter = ui.painter();
    let bg = if response.hovered() || response.clicked() {
        egui::Color32::from_rgb(58, 80, 77)
    } else {
        egui::Color32::from_rgb(45, 62, 60)
    };
    painter.rect_filled(rect, 8.0, bg);

    let teal = egui::Color32::from_rgb(79, 209, 181);
    let stroke = egui::Stroke::new(2.0, teal);
    let center = egui::pos2(rect.center().x, rect.top() + 32.0);
    match icon {
        SelectionIcon::File => {
            let r = egui::Rect::from_center_size(center, egui::vec2(26.0, 32.0));
            painter.rect_stroke(r, 3.0, stroke, egui::StrokeKind::Inside);
            painter.line_segment(
                [
                    egui::pos2(r.right() - 8.0, r.top()),
                    egui::pos2(r.right() - 8.0, r.top() + 8.0),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    egui::pos2(r.right() - 8.0, r.top() + 8.0),
                    egui::pos2(r.right(), r.top() + 8.0),
                ],
                stroke,
            );
        }
        SelectionIcon::Folder => {
            let r = egui::Rect::from_center_size(center + egui::vec2(0.0, 5.0), egui::vec2(36.0, 26.0));
            painter.rect_stroke(r, 3.0, stroke, egui::StrokeKind::Inside);
            let tab = egui::Rect::from_min_size(
                egui::pos2(r.left() + 2.0, r.top() - 9.0),
                egui::vec2(15.0, 9.0),
            );
            painter.rect_stroke(tab, 3.0, stroke, egui::StrokeKind::Inside);
        }
        SelectionIcon::Text => {
            for (i, half) in [14.0, 14.0, 9.0].into_iter().enumerate() {
                let y = center.y - 8.0 + i as f32 * 8.0;
                painter.line_segment(
                    [egui::pos2(center.x - half, y), egui::pos2(center.x + half, y)],
                    stroke,
                );
            }
        }
        SelectionIcon::Paste => {
            let r = egui::Rect::from_center_size(center + egui::vec2(0.0, 3.0), egui::vec2(28.0, 30.0));
            painter.rect_stroke(r, 3.0, stroke, egui::StrokeKind::Inside);
            let clip = egui::Rect::from_center_size(
                egui::pos2(center.x, center.y - 13.0),
                egui::vec2(14.0, 9.0),
            );
            painter.rect_filled(clip, 2.0, teal);
            for (i, half) in [8.0, 8.0].into_iter().enumerate() {
                let y = center.y + i as f32 * 8.0;
                painter.line_segment(
                    [egui::pos2(center.x - half, y), egui::pos2(center.x + half, y)],
                    stroke,
                );
            }
        }
    }
    painter.text(
        egui::pos2(rect.center().x, rect.bottom() - 14.0),
        egui::Align2::CENTER_CENTER,
        label,
        egui::FontId::proportional(15.0),
        ui.visuals().text_color(),
    );
    response.clicked()
}

fn setting_row(ui: &mut egui::Ui, label: &str, value: &mut bool) -> bool {
    let before = *value;
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(label).size(15.0));
        ui.add_space((ui.available_width() - 60.0).max(0.0));
        toggle_switch(ui, value);
    });
    *value != before
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let lang = self.settings.language.clone();
        let mut apply_alias = false;
        let mut lang_changed = false;
        let mut icon_color_changed = false;
        let mut server_settings_changed = false;

        // Reload the sidebar icon when the configured color changes.
        let current_color = self.settings.icon_color.clone();
        let (mr, mg, mb) = color_rgb(&current_color);
        let mark_color = egui::Color32::from_rgb(mr, mg, mb);
        if self.icon_texture.is_none()
            || self.icon_texture_color.as_deref() != Some(current_color.as_str())
        {
            let image = tint_icon(LOGO_256, &current_color);
            let color_image = egui::ColorImage::from_rgba_unmultiplied(
                [image.width() as usize, image.height() as usize],
                image.as_raw(),
            );
            let id = format!("rustsend-icon-{current_color}");
            self.icon_texture = Some(ctx.load_texture(id, color_image, egui::TextureOptions::LINEAR));
            self.icon_texture_color = Some(current_color.clone());
        }

        ctx.request_repaint_after(std::time::Duration::from_millis(200));

        // Tray actions: show the window or terminate the application.
        if self.show_requested.swap(false, Ordering::Relaxed) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        }
        if self.quit_requested.swap(false, Ordering::Relaxed) {
            // A quit from the tray must not be intercepted as "minimize".
            self.exiting = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        // "Minimize to tray" decides what the window close button does.
        if ctx.input(|i| i.viewport().close_requested())
            && self.settings.minimize_to_tray
            && !self.exiting
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        }
        // With the option off, the close proceeds and `on_exit` stops the server.

        while let Ok(line) = self.log_rx.try_recv() {
            if let Some(name) = line.strip_prefix("__history__:") {
                let secs = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs();
                self.settings.history.insert(
                    0,
                    HistoryEntry {
                        name: name.to_string(),
                        time: secs.to_string(),
                    },
                );
                self.settings.history.truncate(50);
                self.settings.save();
                continue;
            }
            self.log_lines.push(line);
        }
        if self.log_lines.len() > 200 {
            self.log_lines.drain(..self.log_lines.len() - 200);
        }

        while let Ok(ready) = self.control_rx.try_recv() {
            match ready {
                Ready::Ok {
                    identity,
                    server,
                    discovery,
                    addresses,
                    multicast_error,
                } => {
                    self.identity = Some(identity);
                    self.server = Some(server);
                    self.discovery = Some(discovery);
                    self.addresses = addresses;
                    self.running = true;
                    self.log("Serwer i discovery uruchomione");
                    if let Some(err) = multicast_error {
                        self.log(format!("Multicast niedostępny: {err}"));
                    }
                }
                Ready::Err(err) => self.log(format!("Start nie udał się: {err}")),
            }
        }

        let mut server_events = Vec::new();
        if let Some(rx) = &mut self.server_rx {
            while let Ok(event) = rx.try_recv() {
                server_events.push(event);
            }
        }
        for event in server_events {
            self.handle_server_event(event);
        }
        let mut discovery_event = false;
        if let Some(rx) = &mut self.discovery_rx {
            while rx.try_recv().is_ok() {
                discovery_event = true;
            }
        }
        if discovery_event {
            self.refresh_devices();
        }

        let ctx = ui.ctx().clone();
        let mut next_page = self.page;

        // Left navigation, matching the original LocalSend layout.
        egui::Panel::left("nav")
            .default_size(250.0)
            .resizable(false)
            .show(ui, |ui| {
            ui.add_space(18.0);
            if let Some(texture) = &self.icon_texture {
                ui.vertical_centered(|ui| {
                    ui.add(
                        egui::Image::new(texture).fit_to_exact_size(egui::vec2(86.0, 86.0)),
                    );
                    ui.add_space(8.0);
                });
            }
            ui.vertical_centered(|ui| {
                ui.label(egui::RichText::new("RustSend").size(32.0).strong());
            });
            ui.add_space(28.0);
            if nav_button(ui, NavIcon::Receive, tr(&lang, "Receive", "Odbierz"), self.page == Page::Receive, mark_color) {
                next_page = Page::Receive;
            }
            if nav_button(ui, NavIcon::Send, tr(&lang, "Send", "Wyślij"), self.page == Page::Send, mark_color) {
                next_page = Page::Send;
            }
            if nav_button(ui, NavIcon::Settings, tr(&lang, "Settings", "Ustawienia"), self.page == Page::Settings, mark_color) {
                next_page = Page::Settings;
            }
            ui.add_space(ui.available_height() - 30.0);
            if ui.button(tr(&lang, "↓  Minimize to tray", "↓  Minimalizuj do trayu")).clicked() {
                if self.settings.minimize_to_tray {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
                } else {
                    self.log(tr(&lang, "Minimize to tray is disabled", "Minimalizowanie do trayu jest wyłączone"));
                }
            }
        });

        egui::CentralPanel::default_margins().show(ui, |ui| match self.page {
            Page::Receive => {
                ui.add_space(40.0);
                ui.vertical_centered(|ui| {
                    let painter = ui.painter();
                    let center = egui::pos2(ui.max_rect().center().x, ui.cursor().top() + 95.0);
                    rustsend_mark(painter, center, 190.0, mark_color);
                    ui.add_space(190.0);
                    ui.label(egui::RichText::new(&self.settings.alias).size(34.0).strong());
                    ui.add_space(4.0);
                    let fp = self
                        .identity
                        .as_ref()
                        .map(|id| id.fingerprint.chars().take(8).collect::<String>())
                        .unwrap_or_else(|| "------".to_string());
                    ui.label(egui::RichText::new(format!("#{fp}")).size(18.0).weak());
                    ui.add_space(16.0);
                    ui.label(format!(
                        "{}: {}",
                        tr(&lang, "Quick Save", "Szybki zapis"),
                        if self.settings.quick_save {
                            tr(&lang, "On", "Włączony")
                        } else {
                            tr(&lang, "Off", "Wyłączony")
                        }
                    ));
                    ui.label(tr(
                        &lang,
                        if self.settings.quick_save {
                            "Files are saved automatically"
                        } else {
                            "Each transfer requires confirmation"
                        },
                        if self.settings.quick_save {
                            "Pliki zapisują się automatycznie"
                        } else {
                            "Każda przesyłka wymaga potwierdzenia"
                        },
                    ));
                    if self.receive_total > 0 {
                        ui.add_space(12.0);
                        let fraction = (self.receive_progress.load(Ordering::Relaxed) as f32
                            / self.receive_total as f32)
                            .min(1.0);
                        ui.add(
                            egui::ProgressBar::new(fraction)
                                .show_percentage()
                                .desired_width(360.0),
                        );
                    }
                });

                if let Some(request) = &self.pending {
                    let request_alias = request.alias.clone();
                    let request_count = request.count;
                    ui.add_space(24.0);
                    egui::Frame::new()
                        .fill(egui::Color32::from_rgb(45, 62, 60))
                        .corner_radius(8.0)
                        .inner_margin(14.0)
                        .show(ui, |ui| {
                            ui.label(format!(
                                "{}: {} — {} {}",
                                tr(&lang, "Incoming from", "Przesyłka od"),
                                request_alias,
                                request_count,
                                tr(&lang, "file(s)", "plik(ów)")
                            ));
                            ui.horizontal(|ui| {
                                if ui.button(tr(&lang, "✔ Accept", "✔ Akceptuj")).clicked() {
                                    self.answer_pending(true);
                                }
                                if ui.button(tr(&lang, "✖ Decline", "✖ Odrzuć")).clicked() {
                                    self.answer_pending(false);
                                }
                            });
                        });
                }
                if self.settings.save_history && !self.settings.history.is_empty() {
                    ui.add_space(20.0);
                    ui.label(egui::RichText::new(tr(&lang, "History", "Historia")).size(18.0).strong());
                    egui::ScrollArea::vertical().max_height(140.0).show(ui, |ui| {
                        for entry in self.settings.history.iter().take(20) {
                            ui.label(format!("{}  ·  {}", entry.time, entry.name));
                        }
                    });
                }
            }

            Page::Send => {
                ui.add_space(12.0);
                ui.vertical_centered(|ui| {
                    ui.label(egui::RichText::new(tr(&lang, "Selection", "Wybór")).size(20.0).strong());
                });
                ui.add_space(8.0);
                ui.vertical_centered(|ui| {
                    ui.columns(4, |cols| {
                        if selection_card(&mut cols[0], SelectionIcon::File, tr(&lang, "File", "Plik")) {
                            if let Some(files) = rfd::FileDialog::new().pick_files() {
                                self.files_to_send.extend(files);
                            }
                        }
                        if selection_card(&mut cols[1], SelectionIcon::Folder, tr(&lang, "Folder", "Folder")) {
                            if let Some(folder) = rfd::FileDialog::new().pick_folder() {
                                for entry in walkdir::WalkDir::new(folder) {
                                    if let Ok(entry) = entry {
                                        if entry.path().is_file() {
                                            self.files_to_send.push(entry.into_path());
                                        }
                                    }
                                }
                            }
                        }
                        if selection_card(&mut cols[2], SelectionIcon::Text, tr(&lang, "Text", "Tekst")) {
                            self.log(tr(&lang, "Type the message in the Text field below", "Wpisz wiadomość w pole Tekst poniżej"));
                        }
                        if selection_card(&mut cols[3], SelectionIcon::Paste, tr(&lang, "Paste", "Wklej")) {
                            self.log(tr(&lang, "Paste: type the text in the field below", "Wklejanie ze schowka: wpisz tekst w pole poniżej"));
                        }
                    });
                });

                if !self.files_to_send.is_empty() {
                    ui.add_space(12.0);
                    ui.horizontal(|ui| {
                        ui.label(format!("{}: {}", tr(&lang, "Selected files", "Wybranych plików"), self.files_to_send.len()));
                        if ui.button(tr(&lang, "Send to selected", "Wyślij do zaznaczonego")).clicked() {
                            if let Some(index) = self.selected {
                                self.send_to(index);
                            } else {
                                self.log(tr(
                                    &lang,
                                    "Click a device card to send",
                                    "Kliknij kartę urządzenia, aby wysłać",
                                ));
                            }
                        }
                        if ui.button(tr(&lang, "Clear", "Wyczyść")).clicked() {
                            self.files_to_send.clear();
                        }
                    });
                    if self.send_total > 0 {
                        ui.add_space(8.0);
                        let fraction = (self.send_progress.load(Ordering::Relaxed) as f32
                            / self.send_total as f32)
                            .min(1.0);
                        ui.add(
                            egui::ProgressBar::new(fraction)
                                .show_percentage()
                                .desired_width(400.0),
                        );
                    }
                }

                ui.add_space(14.0);
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new(tr(&lang, "Nearby devices", "Pobliskie urządzenia")).size(20.0).strong());
                    let announce = ui.button("↻").clicked() || ui.button("◎").clicked();
                    if announce {
                        let discovery = self.discovery.clone();
                        let log_tx = self.log_tx.clone();
                        let announcement_text =
                            tr(&lang, "Announcement sent", "Wysłano ogłoszenie multicast").to_string();
                        if let Some(discovery) = discovery {
                            self.rt.spawn(async move {
                                discovery.announce().await;
                                let _ = log_tx.send(announcement_text);
                            });
                        }
                    }
                    if ui.button(if self.settings.favorites_only { "♥" } else { "♡" }).clicked() {
                        self.settings.favorites_only = !self.settings.favorites_only;
                        self.settings.save();
                    }
                    if ui.button("⚙").clicked() {
                        next_page = Page::Settings;
                    }
                });
                ui.add_space(4.0);
                egui::ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
                    if self.devices.is_empty() {
                        ui.label(tr(
                            &lang,
                            "No devices — make sure they are on the same network.",
                            "Brak urządzeń — upewnij się, że są w tej samej sieci.",
                        ));
                    }
                    let devices = self.devices.clone();
                    for (i, device) in devices.iter().enumerate() {
                        let favorite = self.settings.favorites.contains(&device.fingerprint);
                        if self.settings.favorites_only && !favorite {
                            continue;
                        }
                        let card = egui::Frame::new()
                            .fill(if self.selected == Some(i) {
                                egui::Color32::from_rgb(60, 100, 94)
                            } else {
                                egui::Color32::from_rgb(45, 62, 60)
                            })
                            .corner_radius(8.0)
                            .inner_margin(12.0)
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    monitor_icon(ui);
                                    ui.vertical(|ui| {
                                        ui.label(egui::RichText::new(&device.alias).size(17.0).strong());
                                        ui.horizontal(|ui| {
                                            ui.label(format!("#{}", device.fingerprint.chars().take(4).collect::<String>()));
                                            if let Some(model) = &device.model {
                                                ui.label(model);
                                            }
                                            ui.label(format!("[{}]", device.protocol_str()));
                                        });
                                    });
                                    ui.add_space((ui.available_width() - 60.0).max(0.0));
                                    if ui.button(if favorite { "♥" } else { "♡" }).clicked() {
                                        if favorite {
                                            self.settings.favorites.retain(|f| f != &device.fingerprint);
                                        } else {
                                            self.settings.favorites.push(device.fingerprint.clone());
                                        }
                                        self.settings.save();
                                    }
                                });
                            });
                        let click = ui.interact(
                            card.response.rect,
                            egui::Id::new(("device_card", device.fingerprint.clone())),
                            egui::Sense::click(),
                        );
                        if click.clicked() {
                            // A single click on a device sends right away.
                            self.send_to(i);
                        }
                    }
                });

                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    ui.label(tr(&lang, "Text:", "Tekst:"));
                    let response = ui.text_edit_singleline(&mut self.message);
                    if response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        self.send_message();
                    }
                    if ui.button(tr(&lang, "Send", "Wyślij")).clicked() {
                        if let Some(index) = self.selected {
                            self.send_to(index);
                        } else {
                            self.log(tr(
                                &lang,
                                "Click a device card to send",
                                "Kliknij kartę urządzenia, aby wysłać",
                            ));
                        }
                    }
                });
                ui.add_space(10.0);
                ui.vertical_centered(|ui| {
                    ui.hyperlink_to(
                        tr(&lang, "Troubleshoot", "Rozwiązywanie problemów"),
                        "https://github.com/KR3C1K/RustSend/pulls",
                    );
                    ui.label(tr(&lang, "Make sure the receiver is on the same Wi-Fi network.", "Upewnij się, że odbiorca jest w tej samej sieci Wi-Fi."));
                });

                egui::CollapsingHeader::new(tr(&lang, "Log", "Log")).show(ui, |ui| {
                    egui::ScrollArea::vertical().max_height(140.0).show(ui, |ui| {
                        for line in &self.log_lines {
                            ui.monospace(line);
                        }
                    });
                });
            }

            Page::Settings => {
                ui.add_space(10.0);
                egui::Frame::new()
                    .fill(egui::Color32::from_rgb(24, 34, 34))
                    .corner_radius(8.0)
                    .inner_margin(14.0)
                    .show(ui, |ui| {
                        ui.label(egui::RichText::new(tr(&lang, "Settings", "Ustawienia")).size(20.0).strong());
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            ui.label(tr(&lang, "Device name", "Nazwa urządzenia"));
                            ui.text_edit_singleline(&mut self.alias_edit);
                            if ui.button(tr(&lang, "Apply", "Zastosuj")).clicked() {
                                apply_alias = true;
                            }
                        });
                        ui.horizontal(|ui| {
                            ui.label(tr(&lang, "Theme", "Motyw"));
                            ui.add_space((ui.available_width() - 130.0).max(0.0));
                            ui.button(format!("{}   ▾", self.settings.theme));
                        });
                        ui.horizontal(|ui| {
                            ui.label(tr(&lang, "Language", "Język"));
                            ui.add_space((ui.available_width() - 130.0).max(0.0));
                            egui::ComboBox::from_id_salt("language")
                                .selected_text(format!("{}   ▾", self.settings.language))
                                .show_ui(ui, |ui| {
                                    for option in ["English", "Polski", "System"] {
                                        if ui
                                            .selectable_value(
                                                &mut self.settings.language,
                                                option.to_string(),
                                                option,
                                            )
                                            .clicked()
                                        {
                                            lang_changed = true;
                                        }
                                    }
                                });
                        });
                        ui.horizontal(|ui| {
                            ui.label(tr(&lang, "Icon color", "Kolor ikony"));
                            ui.add_space((ui.available_width() - 130.0).max(0.0));
                            egui::ComboBox::from_id_salt("icon_color")
                                .selected_text(format!("{}   ▾", self.settings.icon_color))
                                .show_ui(ui, |ui| {
                                    for option in [
                                        "LocalSend",
                                        "White",
                                        "Blue",
                                        "Red",
                                        "Yellow",
                                        "Green",
                                    ] {
                                        if ui
                                            .selectable_value(
                                                &mut self.settings.icon_color,
                                                option.to_string(),
                                                option,
                                            )
                                            .clicked()
                                        {
                                            icon_color_changed = true;
                                        }
                                    }
                                });
                        });
                        if setting_row(ui, tr(&lang, "Minimize to tray", "Minimalizuj do trayu"), &mut self.settings.minimize_to_tray) {
                            self.settings.save();
                        }
                        if setting_row(ui, tr(&lang, "Animations", "Animacje"), &mut self.settings.animations) {
                            self.settings.save();
                        }
                    });
                ui.add_space(12.0);
                egui::Frame::new()
                    .fill(egui::Color32::from_rgb(24, 34, 34))
                    .corner_radius(8.0)
                    .inner_margin(14.0)
                    .show(ui, |ui| {
                        ui.label(egui::RichText::new(tr(&lang, "Receive", "Odbierz")).size(20.0).strong());
                        ui.add_space(8.0);
                        if setting_row(ui, tr(&lang, "Quick Save", "Szybki zapis"), &mut self.settings.quick_save) {
                            self.settings.save();
                        }
                        if setting_row(ui, tr(&lang, "Require PIN", "Wymagaj PIN"), &mut self.settings.require_pin) {
                            self.settings.save();
                            server_settings_changed = true;
                        }
                        ui.horizontal(|ui| {
                            ui.label(tr(&lang, "PIN", "PIN"));
                            if ui.text_edit_singleline(&mut self.settings.pin).changed() {
                                self.settings.save();
                                server_settings_changed = true;
                            }
                        });
                        if setting_row(ui, tr(&lang, "Web receive", "Odbiór przez WWW"), &mut self.settings.web_receive) {
                            self.settings.save();
                            server_settings_changed = true;
                        }
                        if setting_row(ui, tr(&lang, "Auto Finish", "Auto zakończenie"), &mut self.settings.auto_finish) {
                            self.settings.save();
                        }
                        if setting_row(ui, tr(&lang, "Save to history", "Zapis do historii"), &mut self.settings.save_history) {
                            self.settings.save();
                        }
                        ui.horizontal(|ui| {
                            ui.label(tr(&lang, "Save to folder", "Folder zapisu"));
                            ui.text_edit_singleline(&mut self.settings.save_dir);
                            if ui.button(tr(&lang, "Choose…", "Wybierz…")).clicked() {
                                self.log(tr(&lang, "Opening folder picker…", "Otwieram selektor folderu…"));
                                if let Some(folder) = rfd::FileDialog::new().pick_folder() {
                                    self.settings.save_dir = folder.to_string_lossy().into_owned();
                                    self.settings.save();
                                    self.log(format!(
                                        "{}: {}",
                                        tr(&lang, "Save folder", "Folder odbioru"),
                                        self.settings.save_dir
                                    ));
                                }
                            }
                        });
                    });
                ui.add_space(12.0);
                egui::Frame::new()
                    .fill(egui::Color32::from_rgb(24, 34, 34))
                    .corner_radius(8.0)
                    .inner_margin(14.0)
                    .show(ui, |ui| {
                        ui.label(egui::RichText::new(tr(&lang, "Network", "Sieć")).size(20.0).strong());
                        ui.add_space(8.0);
                        ui.label(format!("Port: {PORT}"));
                        ui.label(format!("{}: {}", tr(&lang, "Fingerprint", "Odcisk palca"), self.identity.as_ref().map(|i| i.fingerprint.as_str()).unwrap_or("-")));
                        ui.horizontal(|ui| {
                            if !self.running {
                                if ui.button(tr(&lang, "▶ Start server", "▶ Uruchom serwer")).clicked() { self.start(); }
                            } else if ui.button(tr(&lang, "■ Stop server", "■ Zatrzymaj serwer")).clicked() {
                                self.shutdown();
                            }
                        });
                    });
            }
        });

        self.page = next_page;
        if apply_alias {
            self.apply_alias();
        }
        if lang_changed {
            self.settings.save();
        }
        if icon_color_changed {
            self.settings.save();
            *self.icon_color.lock().unwrap() = self.settings.icon_color.clone();
            if let Some(handle) = &self._tray {
                let _ = handle.update(|_| {});
            }
        }
        if server_settings_changed && self.running {
            self.shutdown();
            self.start();
            self.log(tr(&lang, "Server restarted", "Serwer zrestartowany"));
        }
    }

    fn on_exit(&mut self) {
        self.shutdown();
    }
}
