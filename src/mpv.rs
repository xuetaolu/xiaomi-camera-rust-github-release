use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::{
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::windows::named_pipe::ClientOptions,
    runtime::Builder,
    sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel},
    time,
};

const OBSERVED_PROPERTIES: [(i64, &str); 10] = [
    (1, "time-pos"),
    (2, "pause"),
    (3, "speed"),
    (4, "hwdec-current"),
    (5, "path"),
    (6, "video-zoom"),
    (7, "video-align-x"),
    (8, "video-align-y"),
    (9, "video-pan-x"),
    (10, "video-pan-y"),
];
static NEXT_PLAYER_INSTANCE: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct VideoViewState {
    pub zoom: f64,
    pub align_x: f64,
    pub align_y: f64,
    pub pan_x: f64,
    pub pan_y: f64,
}

#[derive(Default, Clone)]
pub struct PlayerStatus {
    pub connected: bool,
    pub position: Option<f64>,
    pub position_updated_at: Option<Instant>,
    pub paused: bool,
    pub speed: f64,
    pub hwdec: Option<String>,
    pub path: Option<String>,
    pub file_loaded_count: u64,
    pub playback_restart_count: u64,
    pub video_view: VideoViewState,
    pub error: Option<String>,
}

pub struct MpvPlayer {
    lane: usize,
    commands: UnboundedSender<Value>,
    status: Arc<Mutex<PlayerStatus>>,
    child: Arc<Mutex<Option<Child>>>,
    shutdown: Arc<AtomicBool>,
    audio_decoding_enabled: AtomicBool,
}

impl MpvPlayer {
    pub fn spawn(
        exe: &Path,
        parent_hwnd: u32,
        lane: usize,
        surface_slot: usize,
        zoom_pan_script: &Path,
    ) -> Result<Self> {
        if !exe.exists() {
            bail!("找不到 mpv.exe：{}", exe.display());
        }
        // Build the worker runtime before launching the child so a runtime
        // initialization failure cannot orphan an mpv process.
        let runtime = Builder::new_current_thread()
            .enable_all()
            .build()
            .context("创建 mpv IPC 运行时失败")?;
        let instance = NEXT_PLAYER_INSTANCE.fetch_add(1, Ordering::Relaxed);
        let pipe = format!(
            r"\\.\pipe\xiaomi_camera_rust_{}_{}_{}_{}",
            std::process::id(),
            lane,
            surface_slot,
            instance
        );
        let child = Command::new(exe)
            .args([
                "--no-config".to_string(),
                "--no-terminal".to_string(),
                "--idle=yes".to_string(),
                "--force-window=yes".to_string(),
                "--keep-open=yes".to_string(),
                "--no-osc".to_string(),
                "--osd-level=0".to_string(),
                "--input-default-bindings=no".to_string(),
                "--input-vo-keyboard=no".to_string(),
                "--input-cursor=yes".to_string(),
                "--input-cursor-passthrough=no".to_string(),
                "--window-dragging=no".to_string(),
                format!("--script={}", zoom_pan_script.display()),
                "--volume=0".to_string(),
                "--volume-max=400".to_string(),
                "--profile=fast".to_string(),
                "--hr-seek=no".to_string(),
                "--cache=yes".to_string(),
                "--demuxer-max-bytes=64MiB".to_string(),
                "--demuxer-max-back-bytes=32MiB".to_string(),
                "--gpu-context=d3d11".to_string(),
                "--vo=gpu".to_string(),
                "--hwdec=d3d11va".to_string(),
                "--video-sync=display-resample".to_string(),
                format!("--wid={parent_hwnd}"),
                format!("--input-ipc-server={pipe}"),
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(0x08000000)
            .spawn()
            .with_context(|| format!("启动第 {} 路 mpv 失败", lane + 1))?;
        let child = Arc::new(Mutex::new(Some(child)));

        let status = Arc::new(Mutex::new(PlayerStatus {
            speed: 1.0,
            ..Default::default()
        }));
        let (commands, receiver) = unbounded_channel();
        let worker_status = Arc::clone(&status);
        let shutdown = Arc::new(AtomicBool::new(false));
        let worker_shutdown = Arc::clone(&shutdown);
        let worker_child = Arc::clone(&child);
        if let Err(error) = thread::Builder::new()
            .name(format!("mpv-ipc-{lane}"))
            .spawn(move || {
                ipc_thread(
                    pipe,
                    receiver,
                    worker_status,
                    worker_shutdown,
                    runtime,
                    worker_child,
                )
            })
        {
            if let Ok(mut child_slot) = child.lock()
                && let Some(mut child) = child_slot.take()
            {
                let _ = child.kill();
                let _ = child.wait();
            }
            return Err(error).context("启动 mpv IPC 线程失败");
        }

        Ok(Self {
            lane,
            commands,
            status,
            child,
            shutdown,
            audio_decoding_enabled: AtomicBool::new(true),
        })
    }

    pub fn status(&self) -> PlayerStatus {
        self.status
            .lock()
            .map(|status| status.clone())
            .unwrap_or_default()
    }

    pub fn load(
        &self,
        path: &Path,
        offset_secs: f64,
        paused: bool,
        audio_enabled: bool,
        skip_non_keyframes: bool,
    ) {
        let path = path.to_string_lossy().to_string();
        self.audio_decoding_enabled
            .store(audio_enabled, Ordering::Release);
        let options = json!({
            "start": format!("{:.3}", offset_secs.max(0.0)),
            "pause": if paused { "yes" } else { "no" },
            "aid": if audio_enabled { "auto" } else { "no" },
            "vd-lavc-skipframe": if skip_non_keyframes {
                "nonkey"
            } else {
                "default"
            }
        });
        self.send(json!({
            "command": ["loadfile", path, "replace", -1, options]
        }));
    }

    pub fn stop_playback(&self) {
        self.send(json!({"command": ["stop"]}));
    }

    pub fn set_paused(&self, paused: bool) {
        self.send(json!({"command": ["set_property", "pause", paused]}));
    }

    pub fn set_speed(&self, speed: f64, skip_non_keyframes: bool) {
        self.send(json!({
            "command": [
                "set_property",
                "vd-lavc-skipframe",
                if skip_non_keyframes {
                    "nonkey"
                } else {
                    "default"
                }
            ]
        }));
        self.send(json!({"command": ["set_property", "speed", speed]}));
    }

    pub fn set_half_resolution_output(&self, enabled: bool) {
        self.send(json!({
            "command": [
                "vf",
                "set",
                if enabled {
                    "@half-resolution:d3d11vpp=scale=0.5"
                } else {
                    ""
                }
            ]
        }));
    }

    pub fn reset_video_view(&self) {
        for (property, value) in [
            ("video-zoom", json!(0.0)),
            ("panscan", json!(0.0)),
            ("video-pan-x", json!(0.0)),
            ("video-pan-y", json!(0.0)),
            ("video-align-x", json!(0.0)),
            ("video-align-y", json!(0.0)),
            ("video-scale-x", json!(1.0)),
            ("video-scale-y", json!(1.0)),
        ] {
            self.send(json!({"command": ["set_property", property, value]}));
        }
    }

    pub fn set_video_view(&self, view: VideoViewState) {
        for (property, value) in [
            ("video-zoom", view.zoom),
            ("video-align-x", view.align_x),
            ("video-align-y", view.align_y),
            ("video-pan-x", view.pan_x),
            ("video-pan-y", view.pan_y),
        ] {
            self.send(json!({"command": ["set_property", property, value]}));
        }
    }

    pub fn set_volume(&self, volume_percent: u16) {
        self.send(json!({
            "command": ["set_property", "volume", volume_percent]
        }));
    }

    pub fn set_audio_decoding_enabled(&self, enabled: bool) {
        if self.audio_decoding_enabled.swap(enabled, Ordering::AcqRel) != enabled {
            self.send(json!({
                "command": ["set_property", "aid", if enabled { "auto" } else { "no" }]
            }));
        }
    }

    pub fn seek(&self, offset_secs: f64) {
        self.send(json!({"command": ["seek", offset_secs.max(0.0), "absolute+exact"]}));
    }

    pub fn seek_fast(&self, offset_secs: f64) {
        self.send(json!({
            "command": ["seek", offset_secs.max(0.0), "absolute+keyframes"]
        }));
    }

    fn send(&self, value: Value) {
        if self.commands.send(value).is_err()
            && let Ok(mut status) = self.status.lock()
        {
            status.error = Some(format!("第 {} 路 mpv 控制管道已关闭", self.lane + 1));
        }
    }

    pub fn terminate(&self) {
        if self.shutdown.swap(true, Ordering::AcqRel) {
            return;
        }
        let _ = self.commands.send(json!({"command": ["quit"]}));
        if let Ok(mut child_slot) = self.child.lock()
            && let Some(mut child) = child_slot.take()
        {
            let _ = child.kill();
            let _ = thread::Builder::new()
                .name(format!("mpv-reap-{}", self.lane))
                .spawn(move || {
                    let _ = child.wait();
                });
        }
    }

    pub fn stop(&self) {
        self.terminate();
    }
}

impl Drop for MpvPlayer {
    fn drop(&mut self) {
        self.terminate();
    }
}

fn ipc_thread(
    pipe_path: String,
    mut commands: UnboundedReceiver<Value>,
    status: Arc<Mutex<PlayerStatus>>,
    shutdown: Arc<AtomicBool>,
    runtime: tokio::runtime::Runtime,
    child: Arc<Mutex<Option<Child>>>,
) {
    runtime.block_on(async move {
        loop {
            if shutdown.load(Ordering::Acquire) {
                return;
            }
            let client = loop {
                if shutdown.load(Ordering::Acquire) {
                    return;
                }
                match ClientOptions::new().open(&pipe_path) {
                    Ok(client) => break client,
                    Err(_) => {
                        if player_process_exited(&child) {
                            mark_player_exited(&status, &shutdown);
                            return;
                        }
                        time::sleep(Duration::from_millis(200)).await;
                    }
                }
            };
            if let Ok(mut current) = status.lock() {
                current.connected = true;
                current.error = None;
            }

            let (read, mut write) = tokio::io::split(client);
            let mut reader = BufReader::new(read);
            let mut line = String::new();
            let mut observe_ok = true;
            for (id, property) in OBSERVED_PROPERTIES {
                if write_json(
                    &mut write,
                    &json!({"command": ["observe_property", id, property]}),
                )
                .await
                .is_err()
                {
                    observe_ok = false;
                    break;
                }
            }
            if !observe_ok {
                if let Ok(mut current) = status.lock() {
                    current.connected = false;
                }
                time::sleep(Duration::from_millis(200)).await;
                continue;
            }
            loop {
                tokio::select! {
                    command = commands.recv() => {
                        let Some(command) = command else { return; };
                        let quit = command.get("command")
                            .and_then(Value::as_array)
                            .and_then(|items| items.first())
                            .and_then(Value::as_str) == Some("quit");
                        if write_json(&mut write, &command).await.is_err() || quit {
                            break;
                        }
                    }
                    read_result = reader.read_line(&mut line) => {
                        match read_result {
                            Ok(0) | Err(_) => break,
                            Ok(_) => {
                                if let Ok(message) = serde_json::from_str::<Value>(&line) {
                                    update_status(&status, &message);
                                }
                                line.clear();
                            }
                        }
                    }
                }
            }
            if let Ok(mut current) = status.lock() {
                current.connected = false;
            }
            if shutdown.load(Ordering::Acquire) {
                return;
            }
            if player_process_exited(&child) {
                mark_player_exited(&status, &shutdown);
                return;
            }
            time::sleep(Duration::from_millis(200)).await;
        }
    });
}

fn player_process_exited(child: &Arc<Mutex<Option<Child>>>) -> bool {
    child
        .lock()
        .ok()
        .and_then(|mut child_slot| {
            child_slot
                .as_mut()
                .and_then(|child| child.try_wait().ok().flatten())
        })
        .is_some()
}

fn mark_player_exited(status: &Arc<Mutex<PlayerStatus>>, shutdown: &AtomicBool) {
    shutdown.store(true, Ordering::Release);
    if let Ok(mut status) = status.lock() {
        status.connected = false;
        status.error = Some("mpv 子进程意外退出".to_string());
    }
}

async fn write_json<W: tokio::io::AsyncWrite + Unpin>(
    writer: &mut W,
    message: &Value,
) -> std::io::Result<()> {
    let bytes = serde_json::to_vec(message).map_err(std::io::Error::other)?;
    writer.write_all(&bytes).await?;
    writer.write_all(b"\n").await
}

fn update_status(status: &Arc<Mutex<PlayerStatus>>, message: &Value) {
    if message.get("event").and_then(Value::as_str) == Some("file-loaded") {
        if let Ok(mut status) = status.lock() {
            status.file_loaded_count = status.file_loaded_count.saturating_add(1);
        }
        return;
    }
    if message.get("event").and_then(Value::as_str) == Some("playback-restart") {
        if let Ok(mut status) = status.lock() {
            status.playback_restart_count = status.playback_restart_count.saturating_add(1);
        }
        return;
    }
    if message.get("event").and_then(Value::as_str) == Some("property-change") {
        let Some(property_id) = message.get("id").and_then(Value::as_i64) else {
            return;
        };
        let data = message.get("data").unwrap_or(&Value::Null);
        if let Ok(mut status) = status.lock() {
            update_observed_property(&mut status, property_id, data);
        }
        return;
    }
    let Some(request_id) = message.get("request_id").and_then(Value::as_i64) else {
        return;
    };
    let Some(data) = message.get("data") else {
        return;
    };
    let Ok(mut status) = status.lock() else {
        return;
    };
    update_observed_property(&mut status, request_id % 10, data);
}

fn update_observed_property(status: &mut PlayerStatus, property_id: i64, data: &Value) {
    match property_id {
        1 => {
            status.position = data.as_f64();
            status.position_updated_at = Some(Instant::now());
        }
        2 => status.paused = data.as_bool().unwrap_or(status.paused),
        3 => status.speed = data.as_f64().unwrap_or(status.speed),
        4 => status.hwdec = data.as_str().map(str::to_string),
        5 => status.path = data.as_str().map(str::to_string),
        6 => status.video_view.zoom = data.as_f64().unwrap_or(status.video_view.zoom),
        7 => status.video_view.align_x = data.as_f64().unwrap_or(status.video_view.align_x),
        8 => status.video_view.align_y = data.as_f64().unwrap_or(status.video_view.align_y),
        9 => status.video_view.pan_x = data.as_f64().unwrap_or(status.video_view.pan_x),
        10 => status.video_view.pan_y = data.as_f64().unwrap_or(status.video_view.pan_y),
        _ => {}
    }
}

pub fn find_mpv(project_root: &Path) -> Option<PathBuf> {
    let local = project_root.join("tools").join("mpv").join("mpv.exe");
    if local.exists() {
        return Some(local);
    }
    std::env::var_os("MPV_PATH")
        .map(PathBuf::from)
        .filter(|path| path.exists())
}
