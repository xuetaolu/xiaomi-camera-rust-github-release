use crate::{
    APP_TITLE,
    catalog::{self, Catalog, Segment},
    mpv::{MpvPlayer, PlayerStatus, VideoViewState, find_mpv},
    native_windows::{NativeMouseInput, NativeSurface, hwnd_value},
    preload::{ReadAhead, ReadAheadItem},
};
use chrono::{Datelike, Duration, Local, Months, NaiveDate, NaiveDateTime, Timelike};
use eframe::egui::{self, Color32, Pos2, Rect, RichText, Sense, Stroke, Vec2};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::mpsc::{self, Receiver},
    thread,
    time::{Duration as StdDuration, Instant},
};

const PLAYBACK_RATES: [f64; 6] = [0.5, 1.0, 2.0, 4.0, 8.0, 16.0];
const FAST_SEEK_TOLERANCE_SECS: f64 = 5.0;
const MIN_PLAYBACK_RATE: f64 = 0.1;
const MAX_PLAYBACK_RATE: f64 = 100.0;
const AUDIO_VOLUME_DEFAULT_PERCENT: u16 = 100;
const AUDIO_VOLUME_MAX_PERCENT: u16 = 400;
const HIGH_SPEED_AUDIO_THRESHOLD_DEFAULT: u16 = 4;
const HIGH_SPEED_AUDIO_THRESHOLD_MIN: u16 = 1;
const HIGH_SPEED_AUDIO_THRESHOLD_MAX: u16 = 100;
const READ_AHEAD_REAL_SECONDS: f64 = 5.0;
const DUAL_MPV_PRELOAD_DEFAULT_SECONDS: u16 = 30;
const DUAL_MPV_PRELOAD_MIN_SECONDS: u16 = 5;
const DUAL_MPV_PRELOAD_MAX_SECONDS: u16 = 60;
const FOUR_PANE_SKIP_THRESHOLD_DEFAULT: u16 = 4;
const FOUR_PANE_SKIP_THRESHOLD_MIN: u16 = 1;
const FOUR_PANE_SKIP_THRESHOLD_MAX: u16 = 100;
const MAGNIFIED_SKIP_THRESHOLD_DEFAULT: u16 = 16;
const MAGNIFIED_SKIP_THRESHOLD_MIN: u16 = 4;
const MAGNIFIED_SKIP_THRESHOLD_MAX: u16 = 100;
const GAP_FRAME_HOLD_SECS: u64 = 3;

fn dual_mpv_preload_default() -> bool {
    true
}

fn audio_volume_default() -> u16 {
    AUDIO_VOLUME_DEFAULT_PERCENT
}

fn high_speed_audio_disable_default() -> bool {
    true
}

fn high_speed_audio_threshold_default() -> u16 {
    HIGH_SPEED_AUDIO_THRESHOLD_DEFAULT
}

fn dual_mpv_preload_seconds_default() -> u16 {
    DUAL_MPV_PRELOAD_DEFAULT_SECONDS
}

fn magnified_skip_threshold_default() -> u16 {
    MAGNIFIED_SKIP_THRESHOLD_DEFAULT
}

fn four_pane_skip_threshold_default() -> u16 {
    FOUR_PANE_SKIP_THRESHOLD_DEFAULT
}

#[derive(Deserialize, Serialize)]
struct PlaybackPositionState {
    version: u8,
    media_root: String,
    position: NaiveDateTime,
    #[serde(default)]
    custom_speed_input: String,
    #[serde(default = "dual_mpv_preload_default")]
    dual_mpv_preload_enabled: bool,
    #[serde(default = "dual_mpv_preload_seconds_default")]
    dual_mpv_preload_seconds: u16,
    #[serde(default = "magnified_skip_threshold_default")]
    magnified_skip_threshold: u16,
    #[serde(default = "four_pane_skip_threshold_default")]
    four_pane_skip_threshold: u16,
    #[serde(default = "audio_volume_default")]
    audio_volume_percent: u16,
    #[serde(default = "high_speed_audio_disable_default")]
    high_speed_audio_disable: bool,
    #[serde(default = "high_speed_audio_threshold_default")]
    high_speed_audio_threshold: u16,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum PaneLoadState {
    #[default]
    Empty,
    Loading,
    Ready,
    Failed,
    GapHold,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LaneAction {
    Load,
    Seek,
    Stop,
}

struct QueuedLaneLoad {
    lane: usize,
    action: LaneAction,
    segment: Option<Segment>,
    offset_secs: f64,
}

struct ActiveLaneLoad {
    action: LaneAction,
    path: Option<PathBuf>,
    offset_secs: f64,
    base_file_loaded_count: u64,
    started_at: Instant,
    synchronized_seek: bool,
    exact_seek_sent: bool,
}

struct StandbyLaneLoad {
    segment: Segment,
    path: PathBuf,
    base_file_loaded_count: u64,
    base_playback_restart_count: u64,
    offset_secs: f64,
    started_at: Instant,
    paused_at: Option<Instant>,
    frame_probe_started: bool,
    promote_pending: bool,
    ready: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TimelineDragMode {
    Seek,
    Pan,
}

struct TimelineDrag {
    mode: TimelineDragMode,
    origin_x: f32,
    origin_view_span: f64,
    origin_view_start: NaiveDateTime,
    track_rect: Rect,
}

#[derive(Clone, Copy)]
struct VideoDrag {
    lane: usize,
    origin_x: i32,
    origin_y: i32,
    pane_width: i32,
    pane_height: i32,
    origin_view: VideoViewState,
}

#[derive(Default)]
struct CalendarPopupResult {
    month: Option<NaiveDate>,
    chosen_date: Option<NaiveDate>,
    close: bool,
}

#[derive(Default)]
struct DecodeOptionsPopupResult {
    close: bool,
    high_speed_skip_non_keyframes: Option<bool>,
    half_resolution_output: Option<bool>,
    magnified_full_quality: Option<bool>,
    dual_mpv_preload_enabled: Option<bool>,
    dual_mpv_preload_seconds: Option<u16>,
    magnified_skip_threshold: Option<u16>,
    four_pane_skip_threshold: Option<u16>,
    high_speed_audio_disable: Option<bool>,
    high_speed_audio_threshold: Option<u16>,
}

pub struct PlayerApp {
    project_root: PathBuf,
    media_root: PathBuf,
    startup_position: Option<NaiveDateTime>,
    catalog: Option<Catalog>,
    scan_receiver: Option<Receiver<Result<Catalog, String>>>,
    scan_in_progress: bool,
    status_note: String,
    selected_date: NaiveDate,
    calendar_month: NaiveDate,
    calendar_popup_visible: bool,
    decode_options_popup_visible: bool,
    playhead_secs: f64,
    timeline_view_start: NaiveDateTime,
    timeline_view_span: f64,
    timeline_follow_playhead: bool,
    timeline_drag: Option<TimelineDrag>,
    video_drag: Option<VideoDrag>,
    playing: bool,
    maximized_lane: Option<usize>,
    speed: f64,
    custom_speed_input: String,
    custom_speed_error: Option<String>,
    high_speed_skip_non_keyframes: bool,
    half_resolution_output: bool,
    magnified_full_quality: bool,
    magnified_skip_threshold: u16,
    four_pane_skip_threshold: u16,
    high_speed_audio_disable: bool,
    high_speed_audio_threshold: u16,
    dual_mpv_preload_enabled: bool,
    dual_mpv_preload_seconds: u16,
    audio_volume_percent: u16,
    audio_lane: Option<usize>,
    active_segments: [Option<Segment>; 4],
    pane_load_states: [PaneLoadState; 4],
    has_displayed_frame: [bool; 4],
    gap_hold_deadline: [Option<Instant>; 4],
    active_lane_loads: [Option<ActiveLaneLoad>; 4],
    manual_load_in_progress: bool,
    last_lane_sync_seek: [Instant; 4],
    players: Vec<MpvPlayer>,
    standby_players: [Option<MpvPlayer>; 4],
    standby_lane_loads: [Option<StandbyLaneLoad>; 4],
    standby_failed_path: [Option<PathBuf>; 4],
    active_player_slots: [usize; 4],
    surface: Option<NativeSurface>,
    surface_attempted: bool,
    pane_rects: [Option<Rect>; 4],
    last_sync: Instant,
    cursor_anchor: Option<(Instant, NaiveDateTime)>,
    playback_rate_sample: Option<(usize, Instant, NaiveDateTime)>,
    measured_playback_speed: Option<f64>,
    last_native_attempt: Instant,
    read_ahead: Option<ReadAhead>,
    read_ahead_plan: Vec<PathBuf>,
}

impl PlayerApp {
    pub fn new(project_root: PathBuf, media_root: PathBuf) -> Self {
        let startup_state = load_playback_state(&project_root, &media_root);
        let startup_position = startup_state.as_ref().map(|state| state.position);
        let custom_speed_input = startup_state
            .as_ref()
            .map(|state| state.custom_speed_input.clone())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "20.0".to_string());
        let selected_date = startup_position
            .as_ref()
            .map(|position| position.date())
            .unwrap_or_else(|| Local::now().date_naive());
        let playhead_secs = startup_position
            .as_ref()
            .map(|position| {
                position.time().num_seconds_from_midnight() as f64
                    + position.time().nanosecond() as f64 / 1_000_000_000.0
            })
            .unwrap_or(0.0);
        let mut app = Self {
            project_root,
            media_root,
            startup_position,
            catalog: None,
            scan_receiver: None,
            scan_in_progress: false,
            status_note: "正在扫描录像目录…".to_string(),
            selected_date,
            calendar_month: first_of_month(selected_date),
            calendar_popup_visible: false,
            decode_options_popup_visible: false,
            playhead_secs,
            timeline_view_start: selected_date.and_hms_opt(0, 0, 0).unwrap(),
            timeline_view_span: 86_400.0,
            timeline_follow_playhead: true,
            timeline_drag: None,
            video_drag: None,
            playing: true,
            maximized_lane: None,
            speed: 1.0,
            custom_speed_input,
            custom_speed_error: None,
            high_speed_skip_non_keyframes: true,
            half_resolution_output: false,
            magnified_full_quality: true,
            magnified_skip_threshold: startup_state
                .as_ref()
                .map(|state| state.magnified_skip_threshold)
                .unwrap_or_else(magnified_skip_threshold_default)
                .clamp(MAGNIFIED_SKIP_THRESHOLD_MIN, MAGNIFIED_SKIP_THRESHOLD_MAX),
            four_pane_skip_threshold: startup_state
                .as_ref()
                .map(|state| state.four_pane_skip_threshold)
                .unwrap_or_else(four_pane_skip_threshold_default)
                .clamp(FOUR_PANE_SKIP_THRESHOLD_MIN, FOUR_PANE_SKIP_THRESHOLD_MAX),
            high_speed_audio_disable: startup_state
                .as_ref()
                .map(|state| state.high_speed_audio_disable)
                .unwrap_or_else(high_speed_audio_disable_default),
            high_speed_audio_threshold: startup_state
                .as_ref()
                .map(|state| state.high_speed_audio_threshold)
                .unwrap_or_else(high_speed_audio_threshold_default)
                .clamp(
                    HIGH_SPEED_AUDIO_THRESHOLD_MIN,
                    HIGH_SPEED_AUDIO_THRESHOLD_MAX,
                ),
            dual_mpv_preload_enabled: startup_state
                .as_ref()
                .map(|state| state.dual_mpv_preload_enabled)
                .unwrap_or_else(dual_mpv_preload_default),
            dual_mpv_preload_seconds: startup_state
                .as_ref()
                .map(|state| state.dual_mpv_preload_seconds)
                .unwrap_or_else(dual_mpv_preload_seconds_default)
                .clamp(DUAL_MPV_PRELOAD_MIN_SECONDS, DUAL_MPV_PRELOAD_MAX_SECONDS),
            audio_volume_percent: startup_state
                .as_ref()
                .map(|state| state.audio_volume_percent)
                .unwrap_or_else(audio_volume_default)
                .min(AUDIO_VOLUME_MAX_PERCENT),
            audio_lane: None,
            active_segments: std::array::from_fn(|_| None),
            pane_load_states: [PaneLoadState::Empty; 4],
            has_displayed_frame: [false; 4],
            gap_hold_deadline: [None; 4],
            active_lane_loads: std::array::from_fn(|_| None),
            manual_load_in_progress: false,
            last_lane_sync_seek: std::array::from_fn(|_| {
                Instant::now() - StdDuration::from_secs(3)
            }),
            players: Vec::new(),
            standby_players: std::array::from_fn(|_| None),
            standby_lane_loads: std::array::from_fn(|_| None),
            standby_failed_path: std::array::from_fn(|_| None),
            active_player_slots: [0; 4],
            surface: None,
            surface_attempted: false,
            pane_rects: std::array::from_fn(|_| None),
            last_sync: Instant::now(),
            cursor_anchor: None,
            playback_rate_sample: None,
            measured_playback_speed: None,
            last_native_attempt: Instant::now() - StdDuration::from_secs(2),
            read_ahead: ReadAhead::spawn(),
            read_ahead_plan: Vec::new(),
        };
        app.start_scan();
        app
    }

    fn start_scan(&mut self) {
        if self.scan_in_progress {
            return;
        }
        let root = self.media_root.clone();
        let cache_path = self.project_root.join(".cache").join("catalog.json");
        let (sender, receiver) = mpsc::channel();
        thread::Builder::new()
            .name("camera-catalog-scan".to_string())
            .spawn(move || {
                let result = catalog::scan(&root, &cache_path).map_err(|error| error.to_string());
                let _ = sender.send(result);
            })
            .ok();
        self.scan_receiver = Some(receiver);
        self.scan_in_progress = true;
        self.status_note = "正在扫描录像目录…".to_string();
    }

    fn receive_scan(&mut self) {
        let result = self
            .scan_receiver
            .as_ref()
            .and_then(|receiver| receiver.try_recv().ok());
        let Some(result) = result else {
            return;
        };
        self.scan_receiver = None;
        self.scan_in_progress = false;
        match result {
            Ok(catalog) => {
                self.status_note = catalog
                    .warnings
                    .first()
                    .cloned()
                    .unwrap_or_else(|| "录像索引已更新".to_string());
                let position_to_keep = if self.catalog.is_some() {
                    Some(self.cursor_time())
                } else {
                    self.startup_position.take()
                };
                let restored_position = position_to_keep.filter(|position| {
                    catalog
                        .lanes
                        .iter()
                        .enumerate()
                        .any(|(lane, _)| catalog.segment_at(lane, *position).is_some())
                });
                let last_recording_start = catalog.latest_date().and_then(|latest_date| {
                    catalog
                        .lanes
                        .iter()
                        .flatten()
                        .filter(|segment| segment.start.date() == latest_date)
                        .max_by_key(|segment| segment.start)
                        .map(|segment| segment.start)
                });
                let position = restored_position
                    .or(last_recording_start)
                    .or(position_to_keep);
                self.catalog = Some(catalog);
                if let Some(position) = position {
                    self.set_cursor_time(position);
                    self.calendar_month = first_of_month(position.date());
                    if self.timeline_view_span >= 86_400.0 {
                        self.timeline_view_start = position.date().and_hms_opt(0, 0, 0).unwrap();
                    }
                }
                if self.players.len() == 4 {
                    self.load_at_cursor();
                }
            }
            Err(error) => {
                self.status_note = format!("读取录像目录失败：{error}");
            }
        }
    }

    fn ensure_players(&mut self) {
        if self.players.len() == 4
            || self.last_native_attempt.elapsed() < StdDuration::from_millis(500)
        {
            return;
        }
        self.last_native_attempt = Instant::now();
        if self.surface.is_none() {
            self.surface = NativeSurface::try_create(APP_TITLE);
        }
        let Some(surface) = &self.surface else {
            return;
        };
        let mouse_capture_available = surface.mouse_hook_available();
        let Some(mpv_exe) = find_mpv(&self.project_root) else {
            self.status_note = "找不到 tools/mpv/mpv.exe；请查看 tools/mpv/README.md".to_string();
            return;
        };
        let zoom_pan_script = self.project_root.join("tools/mpv/zoom_pan.lua");
        if !zoom_pan_script.exists() {
            self.status_note = "找不到 tools/mpv/zoom_pan.lua，鼠标画面控制不可用".to_string();
            return;
        }
        let mut players = Vec::with_capacity(4);
        for lane in 0..4 {
            let parent = hwnd_value(surface.pane(lane, 0));
            match MpvPlayer::spawn(&mpv_exe, parent, lane, 0, &zoom_pan_script) {
                Ok(player) => players.push(player),
                Err(error) => {
                    for player in &players {
                        player.stop();
                    }
                    self.status_note = format!("启动四路播放器失败：{error:#}");
                    return;
                }
            }
        }
        self.players = players;
        self.surface_attempted = true;
        self.status_note = if mouse_capture_available {
            "mpv 四路播放器已启动 · 滚轮缩放/拖动平移已接入".to_string()
        } else {
            "mpv 四路播放器已启动 · 原生鼠标捕获未启用".to_string()
        };
        if self.catalog.is_some() {
            self.load_at_cursor();
        }
    }

    fn apply_native_mouse_inputs(&mut self) {
        let events = self
            .surface
            .as_ref()
            .map(NativeSurface::take_mouse_inputs)
            .unwrap_or_default();
        for event in events {
            match event {
                NativeMouseInput::Wheel { lane, notches } => {
                    if let Some(player) = self.players.get(lane) {
                        let mut view = player.status().video_view;
                        view.zoom = (view.zoom + notches * 0.15).clamp(0.0, 3.0);
                        player.set_video_view(view);
                    }
                }
                NativeMouseInput::DragStart {
                    lane,
                    x,
                    y,
                    pane_width,
                    pane_height,
                } => {
                    if let Some(player) = self.players.get(lane) {
                        self.video_drag = Some(VideoDrag {
                            lane,
                            origin_x: x,
                            origin_y: y,
                            pane_width,
                            pane_height,
                            origin_view: player.status().video_view,
                        });
                    }
                }
                NativeMouseInput::DragMove { lane, x, y } => {
                    let Some(drag) = self.video_drag.filter(|drag| drag.lane == lane) else {
                        continue;
                    };
                    let Some(player) = self.players.get(lane) else {
                        continue;
                    };
                    let scale = 2.0_f64.powf(drag.origin_view.zoom).max(1.0);
                    let mut view = drag.origin_view;
                    view.pan_x = (view.pan_x
                        + (x - drag.origin_x) as f64 / (drag.pane_width.max(1) as f64 * scale))
                        .clamp(-1.0, 1.0);
                    view.pan_y = (view.pan_y
                        + (y - drag.origin_y) as f64 / (drag.pane_height.max(1) as f64 * scale))
                        .clamp(-1.0, 1.0);
                    player.set_video_view(view);
                }
                NativeMouseInput::DragEnd { lane } => {
                    if self.video_drag.is_some_and(|drag| drag.lane == lane) {
                        self.video_drag = None;
                    }
                }
                NativeMouseInput::ContextMenu { lane, x, y } => {
                    let locate_requested = self
                        .surface
                        .as_ref()
                        .is_some_and(|surface| surface.show_locate_file_menu(x, y));
                    if locate_requested {
                        self.reveal_lane_video_file(lane);
                    }
                }
            }
        }
    }

    fn reveal_lane_video_file(&mut self, lane: usize) {
        let path = self
            .active_segments
            .get(lane)
            .and_then(Option::as_ref)
            .map(|segment| segment.path.clone())
            .or_else(|| {
                self.players
                    .get(lane)
                    .and_then(|player| player.status().path)
                    .map(PathBuf::from)
            });
        let Some(path) = path else {
            self.status_note = "当前画面没有对应的视频文件".to_string();
            return;
        };
        if !path.exists() {
            self.status_note = "当前画面对应的视频文件已不存在".to_string();
            return;
        }
        match Command::new("explorer.exe")
            .arg(format!("/select,{}", path.display()))
            .spawn()
        {
            Ok(_) => {
                self.status_note = format!("已在文件资源管理器中定位画面 {} 的视频文件", lane + 1);
            }
            Err(error) => {
                self.status_note = format!("无法打开文件资源管理器：{error}");
            }
        }
    }

    fn cursor_time(&self) -> NaiveDateTime {
        self.selected_date
            .and_hms_opt(0, 0, 0)
            .expect("valid midnight")
            + Duration::milliseconds((self.playhead_secs * 1000.0).round() as i64)
    }

    fn set_cursor_time(&mut self, time: NaiveDateTime) {
        self.selected_date = time.date();
        if !self.calendar_popup_visible {
            self.calendar_month = first_of_month(self.selected_date);
        }
        self.playhead_secs = time.time().num_seconds_from_midnight() as f64
            + time.time().nanosecond() as f64 / 1_000_000_000.0;
        if self.timeline_follow_playhead {
            self.keep_playhead_visible();
        }
    }

    fn choose_date(&mut self, date: NaiveDate) {
        let time_of_day = self.cursor_time().time();
        self.timeline_follow_playhead = true;
        self.selected_date = date;
        self.calendar_month = first_of_month(date);
        self.playhead_secs = time_of_day.num_seconds_from_midnight() as f64
            + time_of_day.nanosecond() as f64 / 1_000_000_000.0;
        if self.timeline_view_span >= 86_400.0 {
            self.timeline_view_start = date.and_hms_opt(0, 0, 0).unwrap();
        } else {
            self.keep_playhead_visible();
        }
        self.load_at_cursor();
    }

    fn zoom_timeline(&mut self, factor: f64) {
        let old_span = self.timeline_view_span;
        let new_span = (old_span * factor).clamp(60.0, 86_400.0);
        if (new_span - old_span).abs() < f64::EPSILON {
            return;
        }
        let playhead = self.cursor_time();
        let view_end =
            self.timeline_view_start + Duration::milliseconds((old_span * 1000.0).round() as i64);
        let (anchor, relative_anchor) =
            if playhead >= self.timeline_view_start && playhead <= view_end {
                (
                    playhead,
                    (playhead - self.timeline_view_start).num_milliseconds() as f64
                        / (old_span * 1000.0),
                )
            } else {
                (
                    self.timeline_view_start
                        + Duration::milliseconds((old_span * 500.0).round() as i64),
                    0.5,
                )
            };
        self.timeline_view_span = new_span;
        self.timeline_view_start =
            anchor - Duration::milliseconds((relative_anchor * new_span * 1000.0).round() as i64);
        self.timeline_follow_playhead = false;
    }

    fn pan_timeline(&mut self, fraction_of_view: f64) {
        self.timeline_view_start += Duration::milliseconds(
            (self.timeline_view_span * fraction_of_view * 1000.0).round() as i64,
        );
        self.timeline_follow_playhead = false;
    }

    fn reset_timeline_view(&mut self) {
        self.timeline_view_start = self.selected_date.and_hms_opt(0, 0, 0).unwrap();
        self.timeline_view_span = 86_400.0;
        self.timeline_follow_playhead = true;
    }

    fn center_timeline_on_playhead(&mut self) {
        self.timeline_view_start = self.cursor_time()
            - Duration::milliseconds((self.timeline_view_span * 500.0).round() as i64);
        self.timeline_follow_playhead = true;
    }

    fn keep_playhead_visible(&mut self) {
        let playhead = self.cursor_time();
        let end = self.timeline_view_start
            + Duration::milliseconds((self.timeline_view_span * 1000.0).round() as i64);
        if playhead < self.timeline_view_start || playhead > end {
            self.timeline_view_start =
                playhead - Duration::milliseconds((self.timeline_view_span * 500.0).round() as i64);
        }
    }

    fn change_date(&mut self, days: i64) {
        if let Some(date) = self.selected_date.checked_add_signed(Duration::days(days)) {
            self.choose_date(date);
        }
    }

    fn load_at_cursor(&mut self) {
        self.load_at_cursor_mode(true, [false; 4]);
    }

    fn retry_lane(&mut self, lane: usize) {
        if lane >= self.players.len() || self.pane_load_states[lane] != PaneLoadState::Failed {
            return;
        }
        self.cancel_read_ahead();
        self.cancel_standby_preloads(true);
        let target = self.cursor_time();
        let segment = self
            .catalog
            .as_ref()
            .and_then(|catalog| catalog.segment_at(lane, target))
            .cloned()
            .or_else(|| self.active_segments[lane].clone());
        let Some(segment) = segment else {
            self.status_note = format!("画面 {} 在当前位置没有录像可重试", lane + 1);
            return;
        };
        if !self.loading_batch_active() {
            for player in &self.players {
                player.set_paused(true);
            }
        }
        let offset_secs = (target - segment.start).num_milliseconds() as f64 / 1000.0;
        self.active_segments[lane] = Some(segment.clone());
        self.gap_hold_deadline[lane] = None;
        self.playback_rate_sample = None;
        self.measured_playback_speed = None;
        self.manual_load_in_progress = true;
        self.pane_load_states[lane] = PaneLoadState::Loading;
        self.start_lane_load(
            QueuedLaneLoad {
                lane,
                action: LaneAction::Load,
                segment: Some(segment),
                offset_secs,
            },
            true,
        );
        self.status_note = format!("正在重试画面 {}", lane + 1);
        self.last_sync = Instant::now();
    }

    fn retry_failed_lanes(&mut self) {
        let failed = (0..self.players.len())
            .filter(|&lane| self.pane_load_states[lane] == PaneLoadState::Failed)
            .collect::<Vec<_>>();
        for lane in failed {
            self.retry_lane(lane);
        }
    }

    fn load_at_cursor_mode(&mut self, serialize: bool, force_reload_lanes: [bool; 4]) {
        if serialize {
            self.cancel_read_ahead();
            self.cancel_standby_preloads(true);
        }
        let target = self.cursor_time();
        self.playback_rate_sample = None;
        self.measured_playback_speed = None;
        self.manual_load_in_progress = serialize;
        let mut selections: [Option<Segment>; 4] = std::array::from_fn(|_| None);
        if let Some(catalog) = &self.catalog {
            for (lane, selection) in selections.iter_mut().enumerate() {
                *selection = catalog.segment_at(lane, target).cloned();
            }
        }

        let in_flight_actions: [Option<LaneAction>; 4] = std::array::from_fn(|lane| {
            self.active_lane_loads[lane]
                .as_ref()
                .map(|active| active.action)
        });
        self.active_lane_loads = std::array::from_fn(|_| None);
        if serialize {
            self.status_note = "正在定位录像".to_string();
        }
        if serialize {
            for player in &self.players {
                player.set_paused(true);
            }
        }
        for lane in 0..4 {
            if self
                .maximized_lane
                .is_some_and(|maximized| maximized != lane)
            {
                continue;
            }
            let old_segment = self.active_segments[lane].clone();
            let old_state = self.pane_load_states[lane];
            let same_file = match (&old_segment, &selections[lane]) {
                (Some(old), Some(new)) => old.path == new.path,
                _ => false,
            };
            if self.players.get(lane).is_none() {
                continue;
            }
            let Some(segment) = selections[lane].clone() else {
                if old_segment.is_none() {
                    self.active_segments[lane] = None;
                    self.pane_load_states[lane] = PaneLoadState::Empty;
                    self.has_displayed_frame[lane] = false;
                    self.gap_hold_deadline[lane] = None;
                    continue;
                }
                if self.has_displayed_frame[lane]
                    && let Some(remaining) = old_segment
                        .as_ref()
                        .and_then(|old| self.gap_hold_remaining(old, target))
                {
                    self.begin_gap_hold(lane, remaining);
                    continue;
                }
                self.active_segments[lane] = None;
                self.gap_hold_deadline[lane] = None;
                let request = QueuedLaneLoad {
                    lane,
                    action: LaneAction::Stop,
                    segment: None,
                    offset_secs: 0.0,
                };
                self.pane_load_states[lane] = PaneLoadState::Loading;
                self.start_lane_load(request, serialize || !self.playing);
                continue;
            };

            self.active_segments[lane] = Some(segment.clone());
            self.gap_hold_deadline[lane] = None;
            let offset = (target - segment.start).num_milliseconds() as f64 / 1000.0;
            let can_replace_seek =
                matches!(old_state, PaneLoadState::Ready | PaneLoadState::GapHold)
                    || in_flight_actions[lane] == Some(LaneAction::Seek);
            // A seek keeps the current video decoder alive. Reopen the file
            // when the skip-frame policy changed so the decoder receives the
            // new file-local option during load.
            let action = if same_file && can_replace_seek && !force_reload_lanes[lane] {
                LaneAction::Seek
            } else {
                LaneAction::Load
            };
            let request = QueuedLaneLoad {
                lane,
                action,
                segment: Some(segment.clone()),
                offset_secs: offset,
            };
            self.pane_load_states[lane] = PaneLoadState::Loading;
            self.start_lane_load(request, serialize || !self.playing);
        }
        self.last_sync = Instant::now();
        if !serialize {
            self.cursor_anchor = self.playing.then_some((Instant::now(), target));
        }
        if !self.loading_batch_active() {
            self.finish_load_batch();
        }
    }

    fn start_lane_load(&mut self, request: QueuedLaneLoad, paused: bool) {
        let lane = request.lane;
        let synchronized_seek = self.manual_load_in_progress;
        let started_at = Instant::now();
        self.gap_hold_deadline[lane] = None;
        let player = &self.players[lane];
        let status = player.status();
        let path = request.segment.as_ref().map(|segment| segment.path.clone());
        match request.action {
            LaneAction::Load => {
                let segment = request
                    .segment
                    .as_ref()
                    .expect("load request has a segment");
                let skip_non_keyframes = self.lane_skips_non_keyframes(lane);
                player.set_volume(self.lane_audio_volume(lane));
                player.load(
                    &segment.path,
                    request.offset_secs,
                    paused || self.lane_should_pause(lane),
                    self.audio_decoding_enabled(),
                    skip_non_keyframes,
                );
                player.set_speed(self.speed, skip_non_keyframes);
            }
            LaneAction::Seek => {
                if synchronized_seek {
                    player.seek(request.offset_secs);
                } else {
                    player.seek_fast(request.offset_secs);
                }
                player.set_volume(self.lane_audio_volume(lane));
            }
            LaneAction::Stop => player.stop_playback(),
        }
        self.pane_load_states[lane] = PaneLoadState::Loading;
        self.active_lane_loads[lane] = Some(ActiveLaneLoad {
            action: request.action,
            path,
            offset_secs: request.offset_secs,
            base_file_loaded_count: status.file_loaded_count,
            started_at,
            synchronized_seek,
            exact_seek_sent: synchronized_seek && request.action == LaneAction::Seek,
        });
    }

    fn advance_lane_loads(&mut self) {
        if !self.loading_batch_active() {
            return;
        }
        for lane in 0..self.players.len() {
            let Some((
                action,
                path,
                offset_secs,
                base_file_loaded_count,
                started_at,
                synchronized_seek,
                exact_seek_sent,
            )) = self.active_lane_loads[lane].as_ref().map(|active| {
                (
                    active.action,
                    active.path.clone(),
                    active.offset_secs,
                    active.base_file_loaded_count,
                    active.started_at,
                    active.synchronized_seek,
                    active.exact_seek_sent,
                )
            })
            else {
                continue;
            };

            let status = self.players[lane].status();
            let path_matches = match (&path, status.path.as_deref()) {
                (Some(expected), Some(actual)) => same_windows_path(expected, actual),
                (None, None) => true,
                _ => false,
            };
            let file_loaded = status.file_loaded_count > base_file_loaded_count;
            let position_is_fresh = status
                .position_updated_at
                .is_some_and(|updated_at| updated_at >= started_at);
            let tolerance = if synchronized_seek {
                1.0
            } else {
                FAST_SEEK_TOLERANCE_SECS
            };
            let reported_position_near_target = status
                .position
                .is_some_and(|position| (position - offset_secs).abs() <= tolerance);
            let position_near_target = reported_position_near_target
                && (!synchronized_seek || position_is_fresh || action == LaneAction::Seek);

            // A file may briefly report its previous time-pos after file-loaded.
            // For a synchronized manual seek, verify the new position and issue
            // one exact seek if initial loading landed on a distant keyframe.
            if synchronized_seek
                && action == LaneAction::Load
                && file_loaded
                && path_matches
                && position_is_fresh
                && !position_near_target
                && !exact_seek_sent
            {
                let seek_started_at = Instant::now();
                if let Some(active) = self.active_lane_loads[lane].as_mut() {
                    active.exact_seek_sent = true;
                    active.started_at = seek_started_at;
                }
                self.players[lane].seek(offset_secs);
                continue;
            }

            let ready = path_matches
                && match action {
                    LaneAction::Load => file_loaded && position_near_target,
                    LaneAction::Seek => position_near_target,
                    LaneAction::Stop => status.path.is_none(),
                };
            let outcome =
                (ready || started_at.elapsed() >= StdDuration::from_secs(25)).then_some((
                    path.is_some(),
                    ready,
                    action,
                    offset_secs,
                    path_matches,
                    file_loaded,
                    status.position,
                    status.error,
                ));
            if let Some((
                has_path,
                ready,
                action,
                target_secs,
                path_matches,
                file_loaded,
                position,
                mpv_error,
            )) = outcome
            {
                if !ready {
                    let detail = if let Some(error) = mpv_error {
                        format!("MPV 错误：{error}")
                    } else if !path_matches {
                        "MPV 尚未切到目标文件".to_string()
                    } else if action == LaneAction::Load && !file_loaded {
                        "MPV 尚未报告文件加载完成".to_string()
                    } else if let Some(position) = position {
                        format!("当前位置 {:.1}s，目标 {:.1}s", position, target_secs)
                    } else {
                        "MPV 尚未报告时间位置".to_string()
                    };
                    self.status_note = format!("画面 {} 定位超时：{}", lane + 1, detail);
                } else if self.status_note == format!("正在重试画面 {}", lane + 1) {
                    self.status_note = format!("画面 {} 重试成功", lane + 1);
                }
                self.pane_load_states[lane] = if ready {
                    if has_path {
                        PaneLoadState::Ready
                    } else {
                        PaneLoadState::Empty
                    }
                } else {
                    PaneLoadState::Failed
                };
                if ready {
                    self.has_displayed_frame[lane] = has_path;
                }
                self.active_lane_loads[lane] = None;
            }
        }

        if !self.loading_batch_active() {
            self.finish_load_batch();
        }
    }

    fn finish_load_batch(&mut self) {
        self.active_lane_loads = std::array::from_fn(|_| None);
        self.manual_load_in_progress = false;
        for lane in 0..self.players.len() {
            match self.pane_load_states[lane] {
                PaneLoadState::Ready => {
                    self.players[lane].set_volume(self.lane_audio_volume(lane));
                    self.players[lane]
                        .set_half_resolution_output(self.lane_half_resolution_output(lane));
                    self.players[lane].set_paused(self.lane_should_pause(lane));
                }
                PaneLoadState::Failed => self.players[lane].set_paused(true),
                PaneLoadState::GapHold => self.players[lane].set_paused(true),
                PaneLoadState::Empty => {
                    self.players[lane].stop_playback();
                    self.players[lane].set_paused(true);
                    self.has_displayed_frame[lane] = false;
                }
                PaneLoadState::Loading => {}
            }
        }
        self.cursor_anchor = self.playing.then_some((Instant::now(), self.cursor_time()));
        self.last_sync = Instant::now();
        self.last_lane_sync_seek = std::array::from_fn(|_| Instant::now());
        if self.status_note == "正在定位录像" {
            self.status_note = "录像定位完成".to_string();
        } else if self.status_note == "正在切换录像片段"
            || self.status_note.ends_with("正在用双 MPV 定位")
        {
            self.status_note = "录像片段已切换".to_string();
        }
    }

    fn loading_batch_active(&self) -> bool {
        self.active_lane_loads.iter().any(Option::is_some)
            || self
                .standby_lane_loads
                .iter()
                .any(|load| load.as_ref().is_some_and(|load| load.promote_pending))
    }

    fn any_pane_loading(&self) -> bool {
        self.pane_load_states.contains(&PaneLoadState::Loading)
    }

    fn lane_should_pause(&self, lane: usize) -> bool {
        !self.playing
            || self.pane_load_states[lane] == PaneLoadState::Failed
            || self.pane_load_states[lane] == PaneLoadState::GapHold
            || self
                .maximized_lane
                .is_some_and(|maximized| maximized != lane)
    }

    fn lane_skips_non_keyframes(&self, lane: usize) -> bool {
        let is_magnified = self.maximized_lane == Some(lane);
        if is_magnified {
            let force_skip_at_magnified_threshold =
                self.speed >= self.magnified_skip_threshold as f64;
            force_skip_at_magnified_threshold
                || (self.high_speed_skip_non_keyframes
                    && !self.magnified_full_quality
                    && self.speed >= 4.0)
        } else {
            self.high_speed_skip_non_keyframes && self.speed >= self.four_pane_skip_threshold as f64
        }
    }

    fn lane_half_resolution_output(&self, lane: usize) -> bool {
        self.half_resolution_output
            && !(self.maximized_lane == Some(lane) && self.magnified_full_quality)
    }

    fn set_maximized_lane(&mut self, lane: Option<usize>) {
        if lane == self.maximized_lane {
            return;
        }
        let previous_skip_modes: [bool; 4] =
            std::array::from_fn(|index| self.lane_skips_non_keyframes(index));
        self.cancel_read_ahead();
        let pending_promotion = self
            .standby_lane_loads
            .iter()
            .any(|load| load.as_ref().is_some_and(|load| load.promote_pending));
        self.cancel_standby_preloads(true);
        let was_maximized = self.maximized_lane.is_some();
        self.maximized_lane = lane;
        let skip_mode_changes: [bool; 4] = std::array::from_fn(|index| {
            previous_skip_modes[index] != self.lane_skips_non_keyframes(index)
        });
        self.playback_rate_sample = None;
        self.measured_playback_speed = None;
        self.last_sync = Instant::now();
        self.cursor_anchor = self.playing.then_some((Instant::now(), self.cursor_time()));

        for index in 0..self.players.len() {
            self.players[index].set_speed(self.speed, self.lane_skips_non_keyframes(index));
            self.players[index].set_half_resolution_output(self.lane_half_resolution_output(index));
        }

        // Returning to the four-pane view, or switching the enlarged lane,
        // resynchronizes the paused panes to the shared playhead.
        if was_maximized || pending_promotion {
            self.load_at_cursor_mode(true, skip_mode_changes);
        } else {
            for index in 0..self.players.len() {
                if self.pane_load_states[index] == PaneLoadState::Ready {
                    self.players[index].set_paused(self.lane_should_pause(index));
                }
            }
        }
    }

    fn set_playing(&mut self, playing: bool) {
        self.playing = playing;
        if !playing {
            self.cancel_read_ahead();
            self.cancel_standby_preloads(false);
        }
        self.cursor_anchor = (playing && !self.manual_load_in_progress)
            .then_some((Instant::now(), self.cursor_time()));
        self.playback_rate_sample = None;
        self.measured_playback_speed = None;
        for lane in 0..4 {
            if !self.standby_lane_loads[lane]
                .as_ref()
                .is_some_and(|load| load.promote_pending)
            {
                continue;
            }
            let Some(standby) = self.standby_players[lane].as_ref() else {
                continue;
            };
            if playing {
                let was_paused = self.standby_lane_loads[lane]
                    .as_ref()
                    .is_some_and(|load| load.paused_at.is_some());
                if was_paused {
                    let status = standby.status();
                    if let Some(load) = self.standby_lane_loads[lane].as_mut() {
                        load.paused_at = None;
                        load.started_at = Instant::now();
                        load.base_playback_restart_count = status.playback_restart_count;
                    }
                    standby.set_speed(1.0, false);
                    let target = self.standby_lane_loads[lane]
                        .as_ref()
                        .map(|load| load.offset_secs)
                        .unwrap_or_default();
                    standby.seek_fast(target);
                }
                standby.set_paused(false);
            } else {
                if let Some(load) = self.standby_lane_loads[lane].as_mut()
                    && load.paused_at.is_none()
                {
                    load.paused_at = Some(Instant::now());
                }
                standby.set_paused(true);
            }
        }
        if self.manual_load_in_progress {
            for player in &self.players {
                player.set_paused(true);
            }
            return;
        }
        if self.loading_batch_active() {
            for (lane, player) in self.players.iter().enumerate() {
                if self.pane_load_states[lane] == PaneLoadState::Ready {
                    player.set_paused(self.lane_should_pause(lane));
                }
            }
            return;
        }
        for (lane, player) in self.players.iter().enumerate() {
            if self.pane_load_states[lane] != PaneLoadState::Loading {
                player.set_paused(self.lane_should_pause(lane));
            }
        }
    }

    fn toggle_playing(&mut self) {
        self.set_playing(!self.playing);
    }

    fn handle_playback_shortcuts(&mut self, ctx: &egui::Context) {
        if ctx.wants_keyboard_input()
            || self.calendar_popup_visible
            || self.decode_options_popup_visible
        {
            return;
        }
        let (toggle, backward, forward) = ctx.input(|input| {
            if input.modifiers.any() {
                return (false, false, false);
            }
            (
                input.key_pressed(egui::Key::Space),
                input.key_pressed(egui::Key::ArrowLeft),
                input.key_pressed(egui::Key::ArrowRight),
            )
        });
        if toggle {
            self.toggle_playing();
        } else if backward {
            self.move_playhead(-10.0);
        } else if forward {
            self.move_playhead(10.0);
        }
    }

    fn set_speed(&mut self, speed: f64) {
        self.cancel_read_ahead();
        self.speed = speed;
        self.playback_rate_sample = None;
        self.measured_playback_speed = None;
        for (lane, player) in self.players.iter().enumerate() {
            player.set_speed(speed, self.lane_skips_non_keyframes(lane));
            if let Some(standby) = &self.standby_players[lane] {
                if self.standby_lane_loads[lane]
                    .as_ref()
                    .is_some_and(|load| load.frame_probe_started || load.promote_pending)
                {
                    standby.set_speed(1.0, false);
                } else {
                    standby.set_speed(speed, self.lane_skips_non_keyframes(lane));
                }
            }
        }
        self.apply_audio_decoding_policy();
    }

    fn set_high_speed_audio_disable(&mut self, enabled: bool) {
        if self.high_speed_audio_disable == enabled {
            return;
        }
        self.high_speed_audio_disable = enabled;
        self.apply_audio_decoding_policy();
        self.save_playback_position();
    }

    fn set_high_speed_audio_threshold(&mut self, threshold: u16) {
        let threshold = threshold.clamp(
            HIGH_SPEED_AUDIO_THRESHOLD_MIN,
            HIGH_SPEED_AUDIO_THRESHOLD_MAX,
        );
        if self.high_speed_audio_threshold == threshold {
            return;
        }
        self.high_speed_audio_threshold = threshold;
        self.apply_audio_decoding_policy();
        self.save_playback_position();
    }

    fn audio_decoding_enabled(&self) -> bool {
        !self.high_speed_audio_disable || self.speed < self.high_speed_audio_threshold as f64
    }

    fn apply_audio_decoding_policy(&self) {
        let enabled = self.audio_decoding_enabled();
        for player in &self.players {
            player.set_audio_decoding_enabled(enabled);
        }
        for standby in self.standby_players.iter().flatten() {
            standby.set_audio_decoding_enabled(false);
        }
    }

    fn set_high_speed_skip_non_keyframes(&mut self, enabled: bool) {
        self.high_speed_skip_non_keyframes = enabled;
        for (lane, player) in self.players.iter().enumerate() {
            player.set_speed(self.speed, self.lane_skips_non_keyframes(lane));
            if let Some(standby) = &self.standby_players[lane] {
                if self.standby_lane_loads[lane]
                    .as_ref()
                    .is_some_and(|load| load.frame_probe_started || load.promote_pending)
                {
                    standby.set_speed(1.0, false);
                } else {
                    standby.set_speed(self.speed, self.lane_skips_non_keyframes(lane));
                }
            }
        }
    }

    fn set_half_resolution_output(&mut self, enabled: bool) {
        self.half_resolution_output = enabled;
        for (lane, player) in self.players.iter().enumerate() {
            player.set_half_resolution_output(self.lane_half_resolution_output(lane));
            if let Some(standby) = &self.standby_players[lane] {
                standby.set_half_resolution_output(self.lane_half_resolution_output(lane));
            }
        }
    }

    fn set_magnified_full_quality(&mut self, enabled: bool) {
        self.magnified_full_quality = enabled;
        for (lane, player) in self.players.iter().enumerate() {
            player.set_speed(self.speed, self.lane_skips_non_keyframes(lane));
            player.set_half_resolution_output(self.lane_half_resolution_output(lane));
            if let Some(standby) = &self.standby_players[lane] {
                if self.standby_lane_loads[lane]
                    .as_ref()
                    .is_some_and(|load| load.frame_probe_started || load.promote_pending)
                {
                    standby.set_speed(1.0, false);
                } else {
                    standby.set_speed(self.speed, self.lane_skips_non_keyframes(lane));
                }
                standby.set_half_resolution_output(self.lane_half_resolution_output(lane));
            }
        }
    }

    fn set_magnified_skip_threshold(&mut self, threshold: u16) {
        let threshold = threshold.clamp(MAGNIFIED_SKIP_THRESHOLD_MIN, MAGNIFIED_SKIP_THRESHOLD_MAX);
        if self.magnified_skip_threshold == threshold {
            return;
        }
        self.magnified_skip_threshold = threshold;
        for (lane, player) in self.players.iter().enumerate() {
            player.set_speed(self.speed, self.lane_skips_non_keyframes(lane));
            if let Some(standby) = &self.standby_players[lane] {
                if self.standby_lane_loads[lane]
                    .as_ref()
                    .is_some_and(|load| load.frame_probe_started || load.promote_pending)
                {
                    standby.set_speed(1.0, false);
                } else {
                    standby.set_speed(self.speed, self.lane_skips_non_keyframes(lane));
                }
            }
        }
        self.save_playback_position();
    }

    fn set_four_pane_skip_threshold(&mut self, threshold: u16) {
        let threshold = threshold.clamp(FOUR_PANE_SKIP_THRESHOLD_MIN, FOUR_PANE_SKIP_THRESHOLD_MAX);
        if self.four_pane_skip_threshold == threshold {
            return;
        }
        self.four_pane_skip_threshold = threshold;
        for (lane, player) in self.players.iter().enumerate() {
            player.set_speed(self.speed, self.lane_skips_non_keyframes(lane));
            if let Some(standby) = &self.standby_players[lane] {
                if self.standby_lane_loads[lane]
                    .as_ref()
                    .is_some_and(|load| load.frame_probe_started || load.promote_pending)
                {
                    standby.set_speed(1.0, false);
                } else {
                    standby.set_speed(self.speed, self.lane_skips_non_keyframes(lane));
                }
            }
        }
        self.save_playback_position();
    }

    fn set_dual_mpv_preload_enabled(&mut self, enabled: bool) {
        if self.dual_mpv_preload_enabled == enabled {
            return;
        }
        if !enabled {
            let pending = (0..4)
                .filter_map(|lane| {
                    self.standby_lane_loads[lane]
                        .as_ref()
                        .filter(|load| load.promote_pending)
                        .map(|load| (lane, load.segment.clone()))
                })
                .collect::<Vec<_>>();
            for (lane, segment) in pending {
                self.fallback_standby_promotion(lane, &segment);
            }
        }
        self.dual_mpv_preload_enabled = enabled;
        self.standby_lane_loads = std::array::from_fn(|_| None);
        self.standby_failed_path = std::array::from_fn(|_| None);
        if !enabled {
            for standby in &mut self.standby_players {
                drop(standby.take());
            }
            self.status_note = "实验双 MPV 预载已关闭".to_string();
        } else {
            self.status_note = "实验双 MPV 预载已开启".to_string();
        }
        self.save_playback_position();
    }

    fn set_dual_mpv_preload_seconds(&mut self, seconds: u16) {
        let seconds = seconds.clamp(DUAL_MPV_PRELOAD_MIN_SECONDS, DUAL_MPV_PRELOAD_MAX_SECONDS);
        if self.dual_mpv_preload_seconds == seconds {
            return;
        }
        self.dual_mpv_preload_seconds = seconds;
        self.save_playback_position();
    }

    fn cancel_standby_preloads(&mut self, include_pending_promotions: bool) {
        for lane in 0..4 {
            let Some(load) = self.standby_lane_loads[lane].as_ref() else {
                continue;
            };
            if !include_pending_promotions && (load.ready || load.promote_pending) {
                continue;
            }
            if load.ready {
                if let Some(standby) = self.standby_players[lane].as_ref() {
                    standby.stop_playback();
                }
            } else {
                drop(self.standby_players[lane].take());
            }
            if include_pending_promotions || !load.promote_pending {
                if let Some(standby) = self.standby_players[lane].as_ref() {
                    standby.stop_playback();
                }
                self.standby_lane_loads[lane] = None;
                self.standby_failed_path[lane] = None;
            }
        }
    }

    fn ensure_standby_player(&mut self, lane: usize) -> bool {
        if self.standby_players[lane].is_some() {
            return true;
        }
        let Some(surface) = self.surface.as_ref() else {
            return false;
        };
        let Some(mpv_exe) = find_mpv(&self.project_root) else {
            self.status_note = "实验双 MPV 无法启动：找不到 mpv.exe".to_string();
            return false;
        };
        let zoom_pan_script = self.project_root.join("tools/mpv/zoom_pan.lua");
        let slot = 1 - self.active_player_slots[lane];
        let parent = hwnd_value(surface.pane(lane, slot));
        match MpvPlayer::spawn(&mpv_exe, parent, lane, slot, &zoom_pan_script) {
            Ok(player) => {
                player.set_volume(0);
                self.standby_players[lane] = Some(player);
                true
            }
            Err(error) => {
                self.status_note = format!(
                    "实验双 MPV 第 {} 路启动失败，继续使用原播放器：{error:#}",
                    lane + 1
                );
                false
            }
        }
    }

    fn update_dual_mpv_preloads(&mut self) {
        if !self.dual_mpv_preload_enabled || self.players.len() != 4 || self.surface.is_none() {
            return;
        }

        // A late boundary can require the hidden player to seek inside the
        // prepared file. Keep the old frame visible until that seek outputs a
        // frame at the requested position, then swap the native surfaces.
        let mut finish_batch_after_promotion = false;
        for lane in 0..4 {
            let pending = self.standby_lane_loads[lane]
                .as_ref()
                .filter(|load| load.promote_pending)
                .map(|load| {
                    (
                        load.segment.clone(),
                        load.offset_secs,
                        load.base_file_loaded_count,
                        load.base_playback_restart_count,
                        load.started_at,
                    )
                });
            let Some((segment, target_offset, base_loaded, base_restart, started_at)) = pending
            else {
                continue;
            };
            if !self.playing {
                continue;
            }
            let status = self.standby_players[lane].as_ref().map(MpvPlayer::status);
            let ready = status.as_ref().is_some_and(|status| {
                status.file_loaded_count > base_loaded
                    && status.playback_restart_count > base_restart
                    && status
                        .position_updated_at
                        .is_some_and(|updated_at| updated_at >= started_at)
                    && status
                        .path
                        .as_deref()
                        .is_some_and(|path| same_windows_path(&segment.path, path))
                    && status
                        .position
                        .is_some_and(|position| (position - target_offset).abs() <= 1.5)
            });
            if ready {
                if let Some(standby) = self.standby_players[lane].as_ref() {
                    standby.set_paused(true);
                }
                if self.finish_standby_promotion(lane, &segment, target_offset) {
                    finish_batch_after_promotion = true;
                }
            } else if started_at.elapsed() >= StdDuration::from_secs(5) {
                self.fallback_standby_promotion(lane, &segment);
            }
        }
        if finish_batch_after_promotion && !self.loading_batch_active() {
            self.finish_load_batch();
        }

        if !self.playing
            || self.manual_load_in_progress
            || self
                .timeline_drag
                .as_ref()
                .is_some_and(|drag| drag.mode == TimelineDragMode::Seek)
        {
            return;
        }

        let at = self.estimated_cursor_time();
        if self.promote_due_standby_preloads(at) {
            return;
        }

        let mut candidates: [Option<Segment>; 4] = std::array::from_fn(|_| None);
        if let Some(catalog) = &self.catalog {
            for (lane, candidate) in candidates.iter_mut().enumerate() {
                if self
                    .maximized_lane
                    .is_some_and(|maximized| maximized != lane)
                {
                    continue;
                }
                let active_path = self.active_segments[lane]
                    .as_ref()
                    .map(|segment| segment.path.as_path());
                // The cursor can enter the next clip between the 750 ms
                // playback-sync polls. Keep its already-open standby player
                // alive until load_changed_lanes promotes it; otherwise the
                // preload pass sees no segment with `start > at`, stops the
                // ready player, and the subsequent sync has to reopen the
                // clip on the active MPV. This race is especially likely at
                // high playback rates and can make only some lanes miss their
                // preloaded clip because each lane has different boundaries.
                let selected_at_cursor = catalog.segment_at(lane, at);
                let next = catalog.lanes[lane]
                    .iter()
                    .filter(|segment| {
                        segment.start > at && Some(segment.path.as_path()) != active_path
                    })
                    .min_by_key(|segment| segment.start);
                // Once a preload has started, keep that same clip selected while
                // it remains the immediate next clip. Small clock corrections
                // around the look-ahead threshold must not stop and restart its
                // MPV process or make the status label alternate between states.
                let retained_candidate = self.standby_lane_loads[lane]
                    .as_ref()
                    .filter(|load| {
                        !load.promote_pending
                            && Some(load.path.as_path()) != active_path
                            && (selected_at_cursor.is_some_and(|segment| segment.path == load.path)
                                || next.is_some_and(|segment| segment.path == load.path))
                    })
                    .map(|load| load.segment.clone());
                if let Some(segment) = retained_candidate {
                    *candidate = Some(segment);
                    continue;
                }
                let Some(next) = next else {
                    continue;
                };
                let seconds_to_start = (next.start - at).num_milliseconds() as f64 / 1000.0;
                if seconds_to_start >= 0.0
                    && seconds_to_start / self.speed.max(0.1)
                        <= self.dual_mpv_preload_seconds as f64
                {
                    *candidate = Some(next.clone());
                }
            }
        }

        for (lane, candidate) in candidates.into_iter().enumerate() {
            let existing = self.standby_lane_loads[lane].as_ref().is_some_and(|load| {
                candidate
                    .as_ref()
                    .is_some_and(|segment| load.path == segment.path)
                    && !load.promote_pending
            });
            if existing {
                let Some(standby) = self.standby_players[lane].as_ref() else {
                    self.standby_lane_loads[lane] = None;
                    continue;
                };
                let status = standby.status();
                let load = self.standby_lane_loads[lane]
                    .as_mut()
                    .expect("existing standby load");
                let path_matches = status
                    .path
                    .as_deref()
                    .is_some_and(|path| same_windows_path(&load.path, path));
                let file_position_ready = status
                    .position
                    .is_some_and(|position| (position - load.offset_secs).abs() <= 1.0)
                    && status
                        .position_updated_at
                        .is_some_and(|updated_at| updated_at >= load.started_at);
                let mut start_frame_probe = false;
                let mut frame_is_ready = false;
                if !load.ready
                    && status.file_loaded_count > load.base_file_loaded_count
                    && path_matches
                {
                    if !load.frame_probe_started && file_position_ready {
                        load.frame_probe_started = true;
                        load.base_playback_restart_count = status.playback_restart_count;
                        load.started_at = Instant::now();
                        start_frame_probe = true;
                    } else if load.frame_probe_started
                        && status.playback_restart_count > load.base_playback_restart_count
                        && file_position_ready
                    {
                        load.ready = true;
                        load.offset_secs = status.position.unwrap_or(0.0);
                        load.started_at = Instant::now();
                        frame_is_ready = true;
                    }
                }
                let timed_out =
                    !load.ready && load.started_at.elapsed() >= StdDuration::from_secs(45);
                let failed_path = timed_out.then(|| load.path.clone());
                let active_view = self.players[lane].status().video_view;
                if !same_video_view(active_view, status.video_view) {
                    standby.set_video_view(active_view);
                }
                if start_frame_probe {
                    standby.set_speed(1.0, false);
                    standby.set_paused(false);
                }
                if frame_is_ready {
                    standby.set_paused(true);
                }
                if timed_out {
                    self.standby_lane_loads[lane] = None;
                    self.standby_failed_path[lane] = failed_path;
                    drop(self.standby_players[lane].take());
                    self.status_note =
                        format!("实验双 MPV 第 {} 路预载超时，切片时使用原播放器", lane + 1);
                }
                continue;
            }

            if candidate.is_none() {
                if let Some(standby) = self.standby_players[lane].as_ref()
                    && self.standby_lane_loads[lane].is_some()
                {
                    standby.stop_playback();
                }
                self.standby_lane_loads[lane] = None;
                self.standby_failed_path[lane] = None;
                continue;
            }

            self.standby_lane_loads[lane] = None;
            let segment = candidate.expect("candidate was checked");
            if self.standby_failed_path[lane].as_ref() == Some(&segment.path) {
                continue;
            }
            self.standby_failed_path[lane] = None;
            if !self.ensure_standby_player(lane) {
                self.standby_failed_path[lane] = Some(segment.path.clone());
                continue;
            }
            let standby = self.standby_players[lane]
                .as_ref()
                .expect("standby player created");
            let standby_status = standby.status();
            let view = self.players[lane].status().video_view;
            standby.set_volume(0);
            standby.set_video_view(view);
            standby.set_speed(1.0, false);
            standby.set_half_resolution_output(self.lane_half_resolution_output(lane));
            standby.load(&segment.path, 0.0, true, false, false);
            self.standby_lane_loads[lane] = Some(StandbyLaneLoad {
                path: segment.path.clone(),
                segment,
                base_file_loaded_count: standby_status.file_loaded_count,
                base_playback_restart_count: standby_status.playback_restart_count,
                offset_secs: 0.0,
                started_at: Instant::now(),
                paused_at: None,
                frame_probe_started: false,
                promote_pending: false,
                ready: false,
            });
        }
    }

    fn promote_due_standby_preloads(&mut self, at: NaiveDateTime) -> bool {
        let Some(catalog) = self.catalog.as_ref() else {
            return false;
        };
        let transitions = (0..4)
            .filter_map(|lane| {
                if self
                    .maximized_lane
                    .is_some_and(|maximized| maximized != lane)
                {
                    return None;
                }
                let segment = catalog.segment_at(lane, at)?.clone();
                let active_path = self.active_segments[lane]
                    .as_ref()
                    .map(|active| active.path.as_path());
                if Some(segment.path.as_path()) == active_path {
                    return None;
                }
                let load = self.standby_lane_loads[lane].as_ref()?;
                (load.ready && !load.promote_pending && load.path == segment.path).then_some((
                    lane,
                    segment.clone(),
                    (at - segment.start).num_milliseconds() as f64 / 1000.0,
                ))
            })
            .collect::<Vec<_>>();
        if transitions.is_empty() {
            return false;
        }

        // Start seeking as soon as the estimated playhead reaches the new clip,
        // before the slower master synchronization poll notices the boundary.
        // Keep the current frame on screen and freeze the shared cursor until
        // every promoted standby reports the requested position.
        self.set_cursor_time(at);
        let mut promoted_any = false;
        for (lane, segment, offset_secs) in transitions {
            if self.try_promote_standby(lane, &segment, offset_secs) {
                promoted_any = true;
            }
        }
        if promoted_any && !self.loading_batch_active() {
            self.status_note = "正在切换录像片段".to_string();
            self.finish_load_batch();
        }
        self.manual_load_in_progress
    }

    fn playback_repaint_delay(&self) -> StdDuration {
        const NORMAL: StdDuration = StdDuration::from_millis(100);
        const NEAR_BOUNDARY: StdDuration = StdDuration::from_millis(16);

        if !self.dual_mpv_preload_enabled
            || !self.playing
            || self.manual_load_in_progress
            || self
                .timeline_drag
                .as_ref()
                .is_some_and(|drag| drag.mode == TimelineDragMode::Seek)
        {
            return NORMAL;
        }
        let Some(catalog) = self.catalog.as_ref() else {
            return NORMAL;
        };

        let at = self.estimated_cursor_time();
        let mut delay = NORMAL;
        for lane in 0..4 {
            if self
                .maximized_lane
                .is_some_and(|maximized| maximized != lane)
            {
                continue;
            }
            let active_path = self.active_segments[lane]
                .as_ref()
                .map(|active| active.path.as_path());
            if let Some(segment) = catalog.segment_at(lane, at)
                && Some(segment.path.as_path()) != active_path
                && self.standby_lane_loads[lane]
                    .as_ref()
                    .is_some_and(|load| load.path == segment.path)
            {
                delay = delay.min(NEAR_BOUNDARY);
                continue;
            }

            let next = catalog.lanes[lane]
                .iter()
                .filter(|segment| segment.start > at && Some(segment.path.as_path()) != active_path)
                .min_by_key(|segment| segment.start);
            let Some(next) = next else {
                continue;
            };
            let real_seconds_until_start =
                (next.start - at).num_milliseconds() as f64 / 1000.0 / self.speed.max(0.1);
            if real_seconds_until_start <= 0.0 {
                delay = delay.min(NEAR_BOUNDARY);
            } else if real_seconds_until_start < delay.as_secs_f64() {
                delay = StdDuration::from_secs_f64(real_seconds_until_start.max(0.001));
            }
        }
        delay
    }

    fn dual_mpv_summary(&self) -> String {
        let loading = self
            .standby_lane_loads
            .iter()
            .filter(|load| load.as_ref().is_some_and(|load| !load.ready))
            .count();
        let ready = self
            .standby_lane_loads
            .iter()
            .filter(|load| load.as_ref().is_some_and(|load| load.ready))
            .count();
        let failed = self
            .standby_failed_path
            .iter()
            .filter(|failed| failed.is_some())
            .count();
        if ready == 0 && loading == 0 && failed == 0 {
            "双 MPV 实验：等待下一片段进入预载范围".to_string()
        } else {
            format!("双 MPV 实验：就绪 {ready} 路，读取中 {loading} 路，回退 {failed} 路")
        }
    }

    fn dual_mpv_lane_status(&self, lane: usize) -> String {
        if self
            .maximized_lane
            .is_some_and(|maximized| maximized != lane)
        {
            return "放大时暂停".to_string();
        }
        let at = self.estimated_cursor_time();
        let active_path = self.active_segments[lane]
            .as_ref()
            .map(|segment| segment.path.as_path());
        let candidate = self.catalog.as_ref().and_then(|catalog| {
            catalog.lanes[lane]
                .iter()
                .filter(|segment| segment.start > at && Some(segment.path.as_path()) != active_path)
                .min_by_key(|segment| segment.start)
        });

        if let Some(load) = self.standby_lane_loads[lane].as_ref() {
            if load.promote_pending {
                return "切换定位中".to_string();
            }
            if load.ready {
                return if self.read_ahead_plan.contains(&load.path) {
                    "下一片 MPV已就绪 · 系统读盘已排队".to_string()
                } else {
                    "下一片 MPV已就绪".to_string()
                };
            }
            return if load.frame_probe_started {
                "下一片解码首帧".to_string()
            } else {
                "下一片打开中".to_string()
            };
        }

        let Some(candidate) = candidate else {
            return "无后续片段".to_string();
        };
        if self.standby_failed_path[lane].as_ref() == Some(&candidate.path) {
            return "MPV回退".to_string();
        }

        let seconds_until_start = (candidate.start - at).num_milliseconds() as f64 / 1000.0;
        let real_seconds_until_start = seconds_until_start / self.speed.max(0.1);
        if real_seconds_until_start > self.dual_mpv_preload_seconds as f64 {
            return format!("距启动预载 {:.0}s", real_seconds_until_start);
        }
        if self.read_ahead_plan.contains(&candidate.path) {
            "下一片系统读盘已排队".to_string()
        } else {
            format!("下一片待启动 · 距切换 {:.0}s", real_seconds_until_start)
        }
    }

    fn try_promote_standby(&mut self, lane: usize, segment: &Segment, offset_secs: f64) -> bool {
        let Some(load) = self.standby_lane_loads[lane].as_ref() else {
            return false;
        };
        if !self.dual_mpv_preload_enabled || !load.ready || load.path != segment.path {
            return false;
        }
        if offset_secs.abs() <= 0.5 {
            return self.finish_standby_promotion(lane, segment, offset_secs);
        }
        let Some(standby) = self.standby_players[lane].as_ref() else {
            return false;
        };
        let status = standby.status();
        let base_file_loaded_count = load.base_file_loaded_count;
        if status.file_loaded_count <= base_file_loaded_count
            || !status
                .path
                .as_deref()
                .is_some_and(|path| same_windows_path(&load.path, path))
        {
            return false;
        }

        standby.set_speed(1.0, false);
        standby.seek_fast(offset_secs);
        standby.set_paused(false);
        if let Some(load) = self.standby_lane_loads[lane].as_mut() {
            load.offset_secs = offset_secs;
            load.base_playback_restart_count = status.playback_restart_count;
            load.started_at = Instant::now();
            load.promote_pending = true;
            load.ready = false;
        }
        self.manual_load_in_progress = true;
        self.cursor_anchor = None;
        self.pane_load_states[lane] = PaneLoadState::Loading;
        for player in &self.players {
            player.set_paused(true);
        }
        self.status_note = format!("画面 {} 正在用双 MPV 定位", lane + 1);
        true
    }

    fn finish_standby_promotion(
        &mut self,
        lane: usize,
        segment: &Segment,
        offset_secs: f64,
    ) -> bool {
        let Some(load) = self.standby_lane_loads[lane].as_ref() else {
            return false;
        };
        if !self.dual_mpv_preload_enabled
            || load.path != segment.path
            || !(load.ready || load.promote_pending)
        {
            return false;
        }
        let base_file_loaded_count = load.base_file_loaded_count;
        let Some(mut next_player) = self.standby_players[lane].take() else {
            return false;
        };
        let next_status = next_player.status();
        if next_status.file_loaded_count <= base_file_loaded_count
            || !next_status
                .path
                .as_deref()
                .is_some_and(|path| same_windows_path(&segment.path, path))
        {
            self.standby_players[lane] = Some(next_player);
            return false;
        }

        let active_view = self.players[lane].status().video_view;
        self.players[lane].set_paused(true);
        self.players[lane].set_volume(0);
        self.players[lane].set_audio_decoding_enabled(false);
        next_player.set_paused(true);
        next_player.set_volume(0);
        next_player.set_audio_decoding_enabled(false);
        next_player.set_video_view(active_view);
        std::mem::swap(&mut self.players[lane], &mut next_player);
        next_player.set_paused(true);
        next_player.set_volume(0);
        next_player.set_audio_decoding_enabled(false);
        self.standby_players[lane] = Some(next_player);
        self.active_player_slots[lane] = 1 - self.active_player_slots[lane];

        self.players[lane].set_speed(self.speed, self.lane_skips_non_keyframes(lane));
        self.players[lane].set_half_resolution_output(self.lane_half_resolution_output(lane));
        self.players[lane].set_video_view(active_view);
        self.players[lane].set_volume(self.lane_audio_volume(lane));
        self.players[lane].set_audio_decoding_enabled(self.audio_decoding_enabled());
        if offset_secs.abs() <= 0.5 && offset_secs > 0.05 {
            self.players[lane].seek_fast(offset_secs);
        }
        self.players[lane].set_paused(true);
        self.active_segments[lane] = Some(segment.clone());
        self.pane_load_states[lane] = PaneLoadState::Ready;
        self.has_displayed_frame[lane] = true;
        self.gap_hold_deadline[lane] = None;
        self.active_lane_loads[lane] = None;
        self.standby_lane_loads[lane] = None;
        self.standby_failed_path[lane] = None;
        true
    }

    fn fallback_standby_promotion(&mut self, lane: usize, prepared_segment: &Segment) {
        let pending_target = self.standby_lane_loads[lane]
            .as_ref()
            .filter(|load| load.promote_pending)
            .map(|load| {
                load.segment.start
                    + Duration::milliseconds((load.offset_secs * 1000.0).round() as i64)
            });
        let target = pending_target.unwrap_or_else(|| self.estimated_cursor_time());
        let segment = self
            .catalog
            .as_ref()
            .and_then(|catalog| catalog.segment_at(lane, target))
            .cloned()
            .unwrap_or_else(|| prepared_segment.clone());
        self.standby_lane_loads[lane] = None;
        self.standby_failed_path[lane] = Some(prepared_segment.path.clone());
        drop(self.standby_players[lane].take());
        self.active_segments[lane] = Some(segment.clone());
        self.pane_load_states[lane] = PaneLoadState::Loading;
        self.gap_hold_deadline[lane] = None;
        let offset_secs = (target - segment.start).num_milliseconds() as f64 / 1000.0;
        self.start_lane_load(
            QueuedLaneLoad {
                lane,
                action: LaneAction::Load,
                segment: Some(segment),
                offset_secs,
            },
            true,
        );
        self.status_note = format!("画面 {} 双 MPV 定位未就绪，已回退原播放器", lane + 1);
    }

    fn set_audio_lane(&mut self, lane: Option<usize>) {
        self.audio_lane = lane;
        for index in 0..self.players.len() {
            self.players[index].set_volume(self.lane_audio_volume(index));
        }
        for standby in self.standby_players.iter().flatten() {
            standby.set_volume(0);
        }
    }

    fn lane_audio_volume(&self, lane: usize) -> u16 {
        if self.audio_lane == Some(lane) {
            self.audio_volume_percent
        } else {
            0
        }
    }

    fn set_audio_volume_percent(&mut self, volume_percent: u16) {
        let volume_percent = volume_percent.min(AUDIO_VOLUME_MAX_PERCENT);
        if self.audio_volume_percent == volume_percent {
            return;
        }
        self.audio_volume_percent = volume_percent;
        for lane in 0..self.players.len() {
            self.players[lane].set_volume(self.lane_audio_volume(lane));
        }
        for standby in self.standby_players.iter().flatten() {
            standby.set_volume(0);
        }
    }

    fn begin_gap_hold(&mut self, lane: usize, remaining: StdDuration) {
        if self.pane_load_states[lane] != PaneLoadState::GapHold {
            self.gap_hold_deadline[lane] = Some(Instant::now() + remaining);
        }
        self.pane_load_states[lane] = PaneLoadState::GapHold;
        self.players[lane].set_paused(true);
    }

    fn gap_hold_remaining(&self, previous: &Segment, target: NaiveDateTime) -> Option<StdDuration> {
        let gap_secs = (target - previous.end()).num_milliseconds() as f64 / 1000.0;
        let speed = self.speed.max(0.1);
        let elapsed_real_secs = gap_secs / speed;
        let remaining_secs = GAP_FRAME_HOLD_SECS as f64 - elapsed_real_secs;
        (gap_secs >= 0.0 && remaining_secs > 0.0)
            .then(|| StdDuration::from_secs_f64(remaining_secs))
    }

    fn expire_gap_holds(&mut self) {
        let now = Instant::now();
        for lane in 0..self.players.len() {
            if self.pane_load_states[lane] != PaneLoadState::GapHold
                || !self.gap_hold_deadline[lane].is_some_and(|deadline| now >= deadline)
            {
                continue;
            }

            self.players[lane].stop_playback();
            self.players[lane].set_paused(true);
            self.active_segments[lane] = None;
            self.pane_load_states[lane] = PaneLoadState::Empty;
            self.has_displayed_frame[lane] = false;
            self.gap_hold_deadline[lane] = None;
        }
    }

    fn move_playhead(&mut self, delta_secs: f64) {
        let target =
            self.cursor_time() + Duration::milliseconds((delta_secs * 1000.0).round() as i64);
        self.timeline_follow_playhead = true;
        self.set_cursor_time(target);
        self.load_at_cursor();
    }

    fn load_changed_lanes(&mut self, target: NaiveDateTime) {
        self.manual_load_in_progress = false;
        let mut changed_any = false;
        for lane in 0..self.players.len() {
            if self
                .maximized_lane
                .is_some_and(|maximized| maximized != lane)
            {
                continue;
            }
            let next = self
                .catalog
                .as_ref()
                .and_then(|catalog| catalog.segment_at(lane, target))
                .cloned();
            let old = self.active_segments[lane].clone();
            let same_file = match (&old, &next) {
                (Some(old), Some(new)) => old.path == new.path,
                (None, None) => true,
                _ => false,
            };
            if same_file {
                continue;
            }

            if next.is_none()
                && self.has_displayed_frame[lane]
                && let Some(remaining) = old
                    .as_ref()
                    .and_then(|previous| self.gap_hold_remaining(previous, target))
            {
                // MPV is configured with keep-open, so at EOF its last decoded
                // frame remains available. Preserve it briefly across a gap
                // instead of stopping the player and flashing black.
                self.begin_gap_hold(lane, remaining);
                continue;
            }

            changed_any = true;
            self.active_segments[lane] = next.clone();
            self.gap_hold_deadline[lane] = None;
            if let Some(segment) = next {
                let offset_secs = (target - segment.start).num_milliseconds() as f64 / 1000.0;
                if self.try_promote_standby(lane, &segment, offset_secs) {
                    changed_any = true;
                    continue;
                }
                // Open a changed clip paused so high playback rates cannot race
                // past the target before the UI confirms the first frame.
                self.start_lane_load(
                    QueuedLaneLoad {
                        lane,
                        action: LaneAction::Load,
                        segment: Some(segment),
                        offset_secs,
                    },
                    true,
                );
            } else {
                self.start_lane_load(
                    QueuedLaneLoad {
                        lane,
                        action: LaneAction::Stop,
                        segment: None,
                        offset_secs: 0.0,
                    },
                    false,
                );
            }
        }

        if changed_any {
            self.status_note = "正在切换录像片段".to_string();
        }
        self.cursor_anchor = if self.manual_load_in_progress {
            None
        } else {
            self.playing.then_some((Instant::now(), target))
        };
        if !self.loading_batch_active() {
            self.finish_load_batch();
        }
    }

    fn estimated_cursor_time(&self) -> NaiveDateTime {
        if self.playing
            && let Some((anchor, time)) = self.cursor_anchor
        {
            return time
                + Duration::milliseconds(
                    (anchor.elapsed().as_secs_f64() * self.speed * 1000.0).round() as i64,
                );
        }
        self.cursor_time()
    }

    fn update_read_ahead(&mut self) {
        let dual_promotion_in_progress = self.dual_mpv_preload_enabled
            && self
                .standby_lane_loads
                .iter()
                .any(|load| load.as_ref().is_some_and(|load| load.promote_pending));
        let can_read_ahead = self.playing
            && (!self.manual_load_in_progress || dual_promotion_in_progress)
            && !self
                .timeline_drag
                .as_ref()
                .is_some_and(|drag| drag.mode == TimelineDragMode::Seek);
        if !can_read_ahead {
            if !self.read_ahead_plan.is_empty() {
                self.cancel_read_ahead();
            }
            return;
        }

        let at = self.estimated_cursor_time();
        let warm_media_secs = self.speed.max(0.1) * READ_AHEAD_REAL_SECONDS;
        let horizon_end = at + Duration::milliseconds((warm_media_secs * 1000.0).round() as i64);
        let mut upcoming = Vec::<(f64, ReadAheadItem)>::new();

        if let Some(catalog) = &self.catalog {
            for (lane, segments) in catalog.lanes.iter().enumerate() {
                if self
                    .maximized_lane
                    .is_some_and(|maximized| maximized != lane)
                {
                    continue;
                }

                // If playback has just crossed a boundary and MPV is still
                // opening that file, warm the range at the actual start offset.
                if let Some(current) = catalog.segment_at(lane, at) {
                    let already_open = self.active_segments[lane]
                        .as_ref()
                        .is_some_and(|active| active.path == current.path)
                        && self.pane_load_states[lane] == PaneLoadState::Ready;
                    if !already_open {
                        let offset_secs = (at - current.start).num_milliseconds() as f64 / 1000.0;
                        let warm_duration_secs =
                            warm_media_secs.min((current.duration_secs - offset_secs).max(0.0));
                        if warm_duration_secs > 0.0 {
                            upcoming.push((
                                0.0,
                                ReadAheadItem {
                                    path: current.path.clone(),
                                    duration_secs: current.duration_secs,
                                    offset_secs,
                                    warm_duration_secs,
                                },
                            ));
                        }
                    }
                }

                // At 30×, five seconds of real playback span 150 seconds of
                // footage. Warm every upcoming clip touched by that interval,
                // including lanes that currently have a gap or are still loading.
                for segment in segments
                    .iter()
                    .filter(|segment| segment.start > at && segment.start < horizon_end)
                {
                    let warm_duration_secs = warm_media_secs.min(segment.duration_secs);
                    if warm_duration_secs <= 0.0 {
                        continue;
                    }
                    let seconds_until_start =
                        (segment.start - at).num_milliseconds() as f64 / 1000.0;
                    upcoming.push((
                        seconds_until_start / self.speed.max(0.1),
                        ReadAheadItem {
                            path: segment.path.clone(),
                            duration_secs: segment.duration_secs,
                            offset_secs: 0.0,
                            warm_duration_secs,
                        },
                    ));
                }
            }
        }

        upcoming.sort_by(|left, right| left.0.total_cmp(&right.0));
        let mut seen = HashSet::new();
        let items = upcoming
            .into_iter()
            .filter_map(|(_, item)| seen.insert(item.path.clone()).then_some(item))
            .collect::<Vec<_>>();
        let next_plan = items
            .iter()
            .map(|item| item.path.clone())
            .collect::<Vec<_>>();
        if next_plan == self.read_ahead_plan {
            return;
        }
        self.read_ahead_plan = next_plan;
        if !items.is_empty()
            && let Some(read_ahead) = &self.read_ahead
        {
            read_ahead.prime(items);
        }
    }

    fn cancel_read_ahead(&mut self) {
        if let Some(read_ahead) = &self.read_ahead {
            read_ahead.cancel();
        }
        self.read_ahead_plan.clear();
    }

    fn update_playback_sync(&mut self) {
        if !self.playing
            || self.players.len() != 4
            || self.manual_load_in_progress
            || self
                .timeline_drag
                .as_ref()
                .is_some_and(|drag| drag.mode == TimelineDragMode::Seek)
            || self.last_sync.elapsed() < StdDuration::from_millis(750)
        {
            return;
        }
        self.last_sync = Instant::now();

        let fresh_masters = (0..4)
            .filter_map(|lane| {
                if self
                    .maximized_lane
                    .is_some_and(|maximized| maximized != lane)
                {
                    return None;
                }
                if self.pane_load_states[lane] != PaneLoadState::Ready {
                    return None;
                }
                let segment = self.active_segments[lane].as_ref()?;
                let status = self.players.get(lane)?.status();
                let position = status.position?;
                let position_updated_at = status.position_updated_at?;
                // MPV can keep reporting the last position while a pane is stalled.
                // Never let an old observation pull the timeline back to that frame.
                if position_updated_at.elapsed() > StdDuration::from_secs(3) {
                    return None;
                }
                let time = if position >= segment.duration_secs - 0.15 {
                    segment.end()
                } else {
                    segment.start + Duration::milliseconds((position * 1000.0).round() as i64)
                };
                Some((lane, time, position_updated_at))
            })
            .collect::<Vec<_>>();
        let preferred_master_lane = self
            .maximized_lane
            .or_else(|| self.playback_rate_sample.map(|(lane, _, _)| lane));
        let master = preferred_master_lane
            .and_then(|preferred| {
                fresh_masters
                    .iter()
                    .copied()
                    .find(|(lane, _, _)| *lane == preferred)
            })
            .or_else(|| {
                fresh_masters
                    .into_iter()
                    .max_by_key(|(_, _, updated_at)| *updated_at)
            });

        let has_ready_or_held_pane = self
            .pane_load_states
            .iter()
            .any(|state| matches!(state, PaneLoadState::Ready | PaneLoadState::GapHold));
        let has_media_at_or_after_cursor = self.catalog.as_ref().is_some_and(|catalog| {
            let cursor = self.cursor_time();
            catalog
                .lanes
                .iter()
                .flatten()
                .any(|segment| segment.end() > cursor)
        });
        if master.is_none() && !has_ready_or_held_pane && !has_media_at_or_after_cursor {
            self.playback_rate_sample = None;
            self.measured_playback_speed = None;
            self.cursor_anchor = None;
            return;
        }

        if let Some((master_lane, master_time, position_updated_at)) = master {
            // Measure between MPV position updates, not UI polls. At high speed,
            // keyframe skipping makes those updates sparse; matching the UI's
            // 750 ms poll interval can alias them into a false 0.0× reading.
            match self.playback_rate_sample {
                Some((sampled_lane, sampled_at, previous_time)) if sampled_lane == master_lane => {
                    if position_updated_at > sampled_at {
                        let elapsed = position_updated_at.duration_since(sampled_at).as_secs_f64();
                        if elapsed >= 0.5 {
                            let advanced =
                                (master_time - previous_time).num_milliseconds() as f64 / 1000.0;
                            self.measured_playback_speed =
                                (advanced >= 0.0).then_some((advanced / elapsed).clamp(0.0, 100.0));
                            self.playback_rate_sample =
                                Some((master_lane, position_updated_at, master_time));
                        }
                    } else if position_updated_at.elapsed() >= StdDuration::from_secs(2) {
                        self.measured_playback_speed = Some(0.0);
                    }
                }
                _ => {
                    self.playback_rate_sample =
                        Some((master_lane, position_updated_at, master_time));
                    self.measured_playback_speed = None;
                }
            }
        } else {
            self.playback_rate_sample = None;
            self.measured_playback_speed = None;
        }

        let mut target = if let Some((_, time, _)) = master {
            self.cursor_anchor = Some((Instant::now(), time));
            time
        } else if let Some((anchor, time)) = self.cursor_anchor {
            time + Duration::milliseconds(
                (anchor.elapsed().as_secs_f64() * self.speed * 1000.0).round() as i64,
            )
        } else {
            self.cursor_time()
        };
        let current = self.cursor_time();
        if target < current {
            // Playback is monotonic. A late/stale pane must not rewind the shared
            // cursor; explicit user seeks are handled before this sync path.
            target = current;
            self.cursor_anchor = Some((Instant::now(), target));
        }
        self.set_cursor_time(target);

        let should_reload = (0..4).any(|lane| {
            if self
                .maximized_lane
                .is_some_and(|maximized| maximized != lane)
            {
                return false;
            }
            let next = self
                .catalog
                .as_ref()
                .and_then(|catalog| catalog.segment_at(lane, target));
            if next.is_none()
                && self.pane_load_states[lane] == PaneLoadState::GapHold
                && self.gap_hold_deadline[lane].is_some_and(|deadline| Instant::now() < deadline)
            {
                return false;
            }
            self.active_segments[lane]
                .as_ref()
                .map(|segment| segment.path.as_os_str())
                != next.map(|segment| segment.path.as_os_str())
        });
        if should_reload {
            self.load_changed_lanes(target);
            return;
        }

        // At high review speeds, correcting every lagging pane with an exact seek
        // creates more random I/O than useful synchronization. Let all panes run
        // at the requested rate; the master pane continues to drive the timeline.
        if self.maximized_lane.is_some() || self.speed >= 4.0 {
            return;
        }

        if let Some((master_lane, master_time, _)) = master {
            for lane in 0..4 {
                if lane == master_lane || self.pane_load_states[lane] != PaneLoadState::Ready {
                    continue;
                }
                let Some(segment) = &self.active_segments[lane] else {
                    continue;
                };
                let Some(actual) = self.players[lane].status().position else {
                    continue;
                };
                let expected = (master_time - segment.start).num_milliseconds() as f64 / 1000.0;
                if (actual - expected).abs() > 1.25
                    && self.last_lane_sync_seek[lane].elapsed() >= StdDuration::from_secs(2)
                {
                    self.players[lane].seek(expected);
                    self.last_lane_sync_seek[lane] = Instant::now();
                }
            }
        }
    }

    fn floating_popup_builder(
        &self,
        ctx: &egui::Context,
        anchor_rect: Rect,
        size: Vec2,
        title: &str,
    ) -> egui::ViewportBuilder {
        let (inner_rect, outer_rect) = ctx.input(|input| {
            let viewport = input.viewport();
            (viewport.inner_rect, viewport.outer_rect)
        });
        let screen_origin = inner_rect.map(|rect| rect.min).unwrap_or(Pos2::ZERO);
        let desired = screen_origin + Vec2::new(anchor_rect.left(), anchor_rect.bottom() + 4.0);
        let position = outer_rect
            .map(|rect| {
                Pos2::new(
                    desired
                        .x
                        .clamp(rect.left(), (rect.right() - size.x).max(rect.left())),
                    desired
                        .y
                        .clamp(rect.top(), (rect.bottom() - size.y).max(rect.top())),
                )
            })
            .unwrap_or(desired);

        egui::ViewportBuilder::default()
            .with_title(title)
            .with_position(position)
            .with_inner_size(size)
            .with_resizable(false)
            .with_decorations(false)
            .with_always_on_top()
            .with_taskbar(false)
    }

    fn recording_days(&self) -> HashSet<NaiveDate> {
        let mut days = HashSet::new();
        if let Some(catalog) = &self.catalog {
            for segment in catalog.lanes.iter().flatten() {
                let end = segment.end();
                let mut date = segment.start.date();
                while date < end.date() {
                    days.insert(date);
                    date += Duration::days(1);
                }
                if end.time().num_seconds_from_midnight() != 0 {
                    days.insert(end.date());
                }
            }
        }
        days
    }

    fn show_calendar_viewport(&mut self, ctx: &egui::Context, anchor_rect: Rect) {
        let viewport_id = egui::ViewportId::from_hash_of("recording-date-calendar");
        let builder =
            self.floating_popup_builder(ctx, anchor_rect, Vec2::new(294.0, 302.0), "录像日期");
        let recording_days = self.recording_days();
        let selected_date = self.selected_date;
        let mut month = self.calendar_month;
        let result = ctx.show_viewport_immediate(viewport_id, builder, |popup_ctx, _class| {
            let mut result = CalendarPopupResult {
                month: Some(month),
                ..Default::default()
            };
            if popup_ctx.input(|input| input.viewport().close_requested()) {
                result.close = true;
                return result;
            }

            egui::CentralPanel::default()
                .frame(egui::Frame::popup(&popup_ctx.style()))
                .show(popup_ctx, |ui| {
                    ui.horizontal(|ui| {
                        if ui.button("‹").clicked()
                            && let Some(previous) = month.checked_sub_months(Months::new(1))
                        {
                            month = first_of_month(previous);
                        }
                        ui.label(
                            RichText::new(format!("{}年 {}月", month.year(), month.month()))
                                .strong(),
                        );
                        if ui.button("›").clicked()
                            && let Some(next) = month.checked_add_months(Months::new(1))
                        {
                            month = first_of_month(next);
                        }
                        if ui.small_button("今天").clicked() {
                            result.chosen_date = Some(Local::now().date_naive());
                            result.close = true;
                        }
                        if ui.small_button("×").clicked() {
                            result.close = true;
                        }
                    });
                    ui.separator();

                    let month_start = first_of_month(month);
                    let grid_start = month_start
                        - Duration::days(month_start.weekday().num_days_from_monday() as i64);
                    egui::Grid::new("calendar-weekdays-floating")
                        .num_columns(7)
                        .spacing(Vec2::new(2.0, 2.0))
                        .show(ui, |ui| {
                            for label in ["一", "二", "三", "四", "五", "六", "日"] {
                                ui.add_sized([36.0, 20.0], egui::Button::new(label).frame(false));
                            }
                            ui.end_row();
                            for week in 0..6 {
                                for weekday in 0..7 {
                                    let date =
                                        grid_start + Duration::days((week * 7 + weekday) as i64);
                                    let in_month = date.year() == month.year()
                                        && date.month() == month.month();
                                    let has_recording = recording_days.contains(&date);
                                    let marker = if has_recording { "•" } else { " " };
                                    let color = if has_recording {
                                        Color32::LIGHT_GREEN
                                    } else if !in_month {
                                        Color32::GRAY
                                    } else {
                                        ui.visuals().text_color()
                                    };
                                    let button = egui::Button::new(
                                        RichText::new(format!("{:02}{marker}", date.day()))
                                            .color(color),
                                    )
                                    .selected(date == selected_date);
                                    if ui.add_sized([36.0, 28.0], button).clicked() {
                                        result.chosen_date = Some(date);
                                        result.close = true;
                                    }
                                }
                                ui.end_row();
                            }
                        });
                    ui.horizontal(|ui| {
                        ui.colored_label(Color32::LIGHT_GREEN, "•");
                        ui.label(RichText::new("有录像").small().weak());
                    });
                });
            result.month = Some(month);
            result
        });

        if let Some(month) = result.month {
            self.calendar_month = month;
        }
        if result.close {
            self.calendar_popup_visible = false;
        }
        if let Some(date) = result.chosen_date {
            self.choose_date(date);
        }
    }

    fn show_decode_options_viewport(&mut self, ctx: &egui::Context, anchor_rect: Rect) {
        let viewport_id = egui::ViewportId::from_hash_of("decode-options-floating");
        let builder =
            self.floating_popup_builder(ctx, anchor_rect, Vec2::new(380.0, 410.0), "解码选项");
        let mut skip_non_keyframes = self.high_speed_skip_non_keyframes;
        let mut half_resolution = self.half_resolution_output;
        let mut full_quality = self.magnified_full_quality;
        let mut magnified_skip_threshold = self.magnified_skip_threshold;
        let mut four_pane_skip_threshold = self.four_pane_skip_threshold;
        let mut high_speed_audio_disable = self.high_speed_audio_disable;
        let mut high_speed_audio_threshold = self.high_speed_audio_threshold;
        let mut dual_mpv_preload = self.dual_mpv_preload_enabled;
        let mut dual_mpv_preload_seconds = self.dual_mpv_preload_seconds;

        let result = ctx.show_viewport_immediate(viewport_id, builder, |popup_ctx, _class| {
            let mut result = DecodeOptionsPopupResult::default();
            if popup_ctx.input(|input| input.viewport().close_requested()) {
                result.close = true;
                return result;
            }
            egui::CentralPanel::default()
                .frame(egui::Frame::popup(&popup_ctx.style()))
                .show(popup_ctx, |ui| {
                    ui.horizontal(|ui| {
                        ui.heading("解码选项");
                        if ui.small_button("×").clicked() {
                            result.close = true;
                        }
                    });
                    ui.separator();
                    let skip = ui.checkbox(&mut skip_non_keyframes, "高速跳过非关键帧");
                    if skip.changed() {
                        result.high_speed_skip_non_keyframes = Some(skip_non_keyframes);
                    }
                    skip.on_hover_text(
                        "四格模式下按下方阈值跳过非关键帧；放大模式可使用单独的跳帧阈值。跳帧会让运动画面更跳。",
                    );
                    ui.horizontal(|ui| {
                        ui.label("四格跳帧阈值");
                        let threshold = ui.add(
                            egui::DragValue::new(&mut four_pane_skip_threshold)
                                .range(
                                    FOUR_PANE_SKIP_THRESHOLD_MIN
                                        ..=FOUR_PANE_SKIP_THRESHOLD_MAX,
                                )
                                .speed(1.0)
                                .suffix("×"),
                        );
                        if threshold.changed() {
                            result.four_pane_skip_threshold = Some(four_pane_skip_threshold);
                        }
                        threshold.on_hover_text(
                            "四格模式启用“高速跳过非关键帧”时，达到或超过此倍率开始跳帧。默认 4×，范围 1–100×，设置会保存。",
                        );
                    });
                    let half = ui.checkbox(
                        &mut half_resolution,
                        "半分辨率输出（1/2）",
                    );
                    if half.changed() {
                        result.half_resolution_output = Some(half_resolution);
                    }
                    half.on_hover_text(
                        "通过 D3D11 视频后处理把输出画面缩小一半；可减轻后处理和渲染负担，但源视频仍按原始分辨率硬解。",
                    );
                    let quality = ui.checkbox(&mut full_quality, "放大时全帧原分辨率");
                    if quality.changed() {
                        result.magnified_full_quality = Some(full_quality);
                    }
                    quality.on_hover_text(
                        "放大单路时，该路保持原分辨率，并在跳帧阈值以下不跳过非关键帧；达到阈值后仍会跳帧。其余三路暂停。默认开启。",
                    );
                    ui.horizontal(|ui| {
                        ui.label("放大跳帧阈值");
                        let threshold = ui.add(
                            egui::DragValue::new(&mut magnified_skip_threshold)
                                .range(
                                    MAGNIFIED_SKIP_THRESHOLD_MIN
                                        ..=MAGNIFIED_SKIP_THRESHOLD_MAX,
                                )
                                .speed(1.0)
                                .suffix("×"),
                        );
                        if threshold.changed() {
                            result.magnified_skip_threshold = Some(magnified_skip_threshold);
                        }
                        threshold.on_hover_text(
                            "放大时达到或超过此倍率会强制跳过非关键帧。启用原分辨率时，低于阈值不跳帧；跳帧不会降低分辨率。默认 16×，设置会保存。",
                        );
                    });
                    ui.separator();
                    let audio_disable =
                        ui.checkbox(&mut high_speed_audio_disable, "高速停用音频解码");
                    if audio_disable.changed() {
                        result.high_speed_audio_disable = Some(high_speed_audio_disable);
                    }
                    audio_disable.on_hover_text(
                        "播放速度达到下方阈值时，MPV 使用 aid=no 禁用音轨，不只把音量设为 0；降低速度后恢复自动音轨。",
                    );
                    ui.horizontal(|ui| {
                        ui.label("音频停用阈值");
                        let threshold = ui.add(
                            egui::DragValue::new(&mut high_speed_audio_threshold)
                                .range(
                                    HIGH_SPEED_AUDIO_THRESHOLD_MIN
                                        ..=HIGH_SPEED_AUDIO_THRESHOLD_MAX,
                                )
                                .speed(1.0)
                                .suffix("×"),
                        );
                        if threshold.changed() {
                            result.high_speed_audio_threshold = Some(high_speed_audio_threshold);
                        }
                        threshold.on_hover_text(
                            "达到或超过此倍率时不解码音频。默认 4×，范围 1–100×，设置会保存。",
                        );
                    });
                    ui.separator();
                    let dual = ui.checkbox(
                        &mut dual_mpv_preload,
                        "实验：双 MPV 预载下一片段",
                    );
                    if dual.changed() {
                        result.dual_mpv_preload_enabled = Some(dual_mpv_preload);
                    }
                    dual.on_hover_text(
                        "为即将播放的每路额外启动一个隐藏 mpv，在下方设置的时间内打开并探测下一片段首帧。就绪后切换，未就绪时沿用原播放器。会增加播放器进程、硬解会话和磁盘读取。",
                    );
                    let preload = ui.add(
                        egui::Slider::new(
                            &mut dual_mpv_preload_seconds,
                            DUAL_MPV_PRELOAD_MIN_SECONDS..=DUAL_MPV_PRELOAD_MAX_SECONDS,
                        )
                        .text("提前预载（秒）"),
                    );
                    if preload.changed() {
                        result.dual_mpv_preload_seconds = Some(dual_mpv_preload_seconds);
                    }
                    preload.on_hover_text(
                        "设置离片段切换还有多少秒实际播放时间时开始预载（5–60 秒，默认 30 秒）。倍速越高，对应的录像时间范围越长；设大后隐藏 MPV 会更早占用解码器和内存。",
                    );
                });
            result
        });

        if result.close {
            self.decode_options_popup_visible = false;
        }
        if let Some(enabled) = result.high_speed_skip_non_keyframes {
            self.set_high_speed_skip_non_keyframes(enabled);
        }
        if let Some(enabled) = result.half_resolution_output {
            self.set_half_resolution_output(enabled);
        }
        if let Some(enabled) = result.magnified_full_quality {
            self.set_magnified_full_quality(enabled);
        }
        if let Some(threshold) = result.magnified_skip_threshold {
            self.set_magnified_skip_threshold(threshold);
        }
        if let Some(threshold) = result.four_pane_skip_threshold {
            self.set_four_pane_skip_threshold(threshold);
        }
        if let Some(enabled) = result.high_speed_audio_disable {
            self.set_high_speed_audio_disable(enabled);
        }
        if let Some(threshold) = result.high_speed_audio_threshold {
            self.set_high_speed_audio_threshold(threshold);
        }
        if let Some(enabled) = result.dual_mpv_preload_enabled {
            self.set_dual_mpv_preload_enabled(enabled);
        }
        if let Some(seconds) = result.dual_mpv_preload_seconds {
            self.set_dual_mpv_preload_seconds(seconds);
        }
    }

    fn render_toolbar(&mut self, ctx: &egui::Context) {
        let mut calendar_anchor = None;
        let mut decode_options_anchor = None;
        let mut popup_button_clicked = false;
        egui::TopBottomPanel::top("toolbar")
            .resizable(false)
            .show(ctx, |ui| {
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    if ui.button("◀ 前一天").clicked() {
                        self.change_date(-1);
                    }
                    let date_response =
                        ui.button(format!("日期 {} ▾", self.selected_date.format("%Y-%m-%d")));
                    calendar_anchor = Some(date_response.rect);
                    if date_response.clicked() {
                        popup_button_clicked = true;
                        self.calendar_popup_visible = !self.calendar_popup_visible;
                        self.decode_options_popup_visible = false;
                    }
                    if ui.button("后一天 ▶").clicked() {
                        self.change_date(1);
                    }
                    if ui.button("刷新录像").clicked() {
                        self.start_scan();
                    }
                    ui.separator();
                    if ui
                        .button(if self.playing {
                            "❚❚ 暂停"
                        } else {
                            "▶ 播放"
                        })
                        .clicked()
                    {
                        self.toggle_playing();
                    }
                    if ui.button("−10 秒").clicked() {
                        self.move_playhead(-10.0);
                    }
                    if ui.button("+10 秒").clicked() {
                        self.move_playhead(10.0);
                    }
                    ui.label("倍速");
                    for rate in PLAYBACK_RATES {
                        if ui
                            .selectable_label(
                                (self.speed - rate).abs() < f64::EPSILON,
                                format!("{rate:.1}×"),
                            )
                            .clicked()
                        {
                            self.set_speed(rate);
                        }
                    }
                    let speed_input = ui.add(
                        egui::TextEdit::singleline(&mut self.custom_speed_input)
                            .desired_width(58.0)
                            .hint_text("0.1–100"),
                    );
                    let enter_pressed = speed_input.lost_focus()
                        && ui.input(|input| input.key_pressed(egui::Key::Enter));
                    speed_input.on_hover_text("自定义倍率范围：0.1× 到 100×");
                    ui.label("×");
                    let use_custom_speed = ui.button("使用自定义倍率").clicked();
                    if use_custom_speed || enter_pressed {
                        match self.custom_speed_input.trim().parse::<f64>() {
                            Ok(rate)
                                if rate.is_finite()
                                    && (MIN_PLAYBACK_RATE..=MAX_PLAYBACK_RATE).contains(&rate) =>
                            {
                                self.set_speed(rate);
                                self.custom_speed_input = format!("{rate:.2}");
                                self.custom_speed_error = None;
                            }
                            _ => {
                                self.custom_speed_error =
                                    Some("请输入 0.1 到 100 之间的有效数字。".to_string());
                            }
                        }
                    }
                    if let Some(error) = &self.custom_speed_error {
                        ui.colored_label(Color32::LIGHT_RED, error);
                    }
                    let decode_response = ui.button("解码选项 ▾");
                    decode_options_anchor = Some(decode_response.rect);
                    if decode_response.clicked() {
                        popup_button_clicked = true;
                        self.decode_options_popup_visible = !self.decode_options_popup_visible;
                        self.calendar_popup_visible = false;
                    }
                    ui.separator();
                    if ui
                        .selectable_label(self.audio_lane.is_none(), "全部静音")
                        .clicked()
                    {
                        self.set_audio_lane(None);
                    }
                    ui.separator();
                    ui.label("音量");
                    let mut volume_percent = self.audio_volume_percent;
                    let volume_response = ui.add_sized(
                        [108.0, 18.0],
                        egui::Slider::new(&mut volume_percent, 0..=AUDIO_VOLUME_MAX_PERCENT)
                            .show_value(false),
                    );
                    let volume_changed = volume_response.changed();
                    let volume_dragged = volume_response.dragged();
                    let volume_drag_stopped = volume_response.drag_stopped();
                    volume_response.on_hover_text(
                        "调节当前独听声道的 MPV 音量：100% 为原始音量，最高 400%。",
                    );
                    if volume_changed {
                        self.set_audio_volume_percent(volume_percent);
                    }
                    if volume_drag_stopped || (volume_changed && !volume_dragged) {
                        self.save_playback_position();
                    }
                    ui.label(format!("{volume_percent}%"));
                });
                ui.horizontal(|ui| {
                    if let Some(lane) = self.maximized_lane {
                        ui.colored_label(
                            Color32::LIGHT_BLUE,
                            format!("画面 {} 放大播放 · 其余三路暂停", lane + 1),
                        );
                    }
                    let total = self
                        .catalog
                        .as_ref()
                        .map(|catalog| catalog.lanes.iter().map(Vec::len).sum::<usize>())
                        .unwrap_or_default();
                    ui.label(format!(
                        "{}  ·  {} 个录像片段{}",
                        self.status_note,
                        total,
                        if self.scan_in_progress {
                            "  ·  扫描中"
                        } else {
                            ""
                        }
                    ));
                    if !self.audio_decoding_enabled() {
                        ui.colored_label(Color32::LIGHT_GRAY, "高速音频已停用")
                            .on_hover_text(format!(
                                "当前 {:.2}× 已达到音频停用阈值 {:.0}×；MPV 不选择音轨。降低速度后会按独听设置恢复。",
                                self.speed, self.high_speed_audio_threshold
                            ));
                    }
                    if self.dual_mpv_preload_enabled {
                        ui.separator();
                        ui.colored_label(Color32::LIGHT_BLUE, self.dual_mpv_summary());
                    }
                    if self.loading_batch_active() {
                        let active = self
                            .active_lane_loads
                            .iter()
                            .filter(|request| request.is_some())
                            .count();
                        let completed = self
                            .pane_load_states
                            .iter()
                            .filter(|state| {
                                matches!(
                                    state,
                                    PaneLoadState::Ready
                                        | PaneLoadState::GapHold
                                        | PaneLoadState::Empty
                                        | PaneLoadState::Failed
                                )
                            })
                            .count();
                        ui.colored_label(
                            Color32::LIGHT_BLUE,
                            format!("并发读取 {active} 路 · {completed}/4 路已处理"),
                        );
                    } else if self.any_pane_loading() {
                        ui.colored_label(Color32::LIGHT_BLUE, "正在切换录像片段");
                    }
                    if self.pane_load_states.contains(&PaneLoadState::Failed)
                        && ui.button("重试失败画面").clicked()
                    {
                        self.retry_failed_lanes();
                    }
                    if let Some(hwdec) = self
                        .players
                        .first()
                        .map(MpvPlayer::status)
                        .and_then(|status| status.hwdec)
                    {
                        ui.label(format!("mpv 解码器：{hwdec}"));
                    }
                    if self.playing {
                        let mpv_speed = self
                            .players
                            .first()
                            .map(MpvPlayer::status)
                            .map(|status| status.speed)
                            .unwrap_or(self.speed);
                        let measured = self
                            .measured_playback_speed
                            .map(|speed| format!("{speed:.1}×"))
                            .unwrap_or_else(|| "测量中".to_string());
                        let active_lane_skips = self
                            .maximized_lane
                            .map(|lane| self.lane_skips_non_keyframes(lane))
                            .unwrap_or_else(|| {
                                self.high_speed_skip_non_keyframes
                                    && self.speed >= self.four_pane_skip_threshold as f64
                            });
                        let decode_note =
                            if self.maximized_lane.is_some() && active_lane_skips {
                                " · 放大跳帧"
                            } else if self.maximized_lane.is_some()
                                && self.magnified_full_quality
                            {
                                " · 放大全帧"
                            } else if active_lane_skips {
                                " · 高速抽帧"
                            } else {
                                ""
                            };
                        let speed_label = ui.label(format!(
                            "MPV {mpv_speed:.1}× · 实播 {measured}{decode_note}"
                        ));
                        if active_lane_skips {
                            let hint = if self.maximized_lane.is_some()
                                && self.speed >= self.magnified_skip_threshold as f64
                            {
                                format!(
                                    "放大画面达到或超过 {:.0}× 时强制跳过非关键帧，输出分辨率保持原设置。",
                                    self.magnified_skip_threshold
                                )
                            } else if self.maximized_lane.is_some() {
                                "放大画面正在按高速跳帧开关跳过非关键帧。".to_string()
                            } else {
                                format!(
                                    "四格播放达到或超过 {:.0}× 时跳过非关键帧；可在“解码选项”调整阈值或关闭开关。",
                                    self.four_pane_skip_threshold
                                )
                            };
                            speed_label.on_hover_text(hint);
                        }
                    }
                    if self.surface_attempted && self.players.len() != 4 {
                        ui.colored_label(Color32::LIGHT_RED, "播放器未全部启动");
                    }
                });
                ui.add_space(4.0);
            });

        if ctx.input(|input| input.pointer.any_pressed()) && !popup_button_clicked {
            self.calendar_popup_visible = false;
            self.decode_options_popup_visible = false;
        }
        if self.calendar_popup_visible {
            if let Some(anchor) = calendar_anchor {
                self.show_calendar_viewport(ctx, anchor);
            } else {
                self.calendar_popup_visible = false;
            }
        }
        if self.decode_options_popup_visible {
            if let Some(anchor) = decode_options_anchor {
                self.show_decode_options_viewport(ctx, anchor);
            } else {
                self.decode_options_popup_visible = false;
            }
        }
    }

    fn render_timeline(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::bottom("timeline")
            .resizable(false)
            .exact_height(146.0)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!(
                            "{}   {}",
                            self.selected_date.format("%Y-%m-%d"),
                            format_time(self.playhead_secs)
                        ))
                        .strong(),
                    );
                    ui.label("点轨道跳转 · 拖黄标定位/空白平移 · 空格播放 · ←/→ ±10秒");
                    if ui.button("−").clicked() {
                        self.zoom_timeline(2.0);
                    }
                    if ui.button("+").clicked() {
                        self.zoom_timeline(0.5);
                    }
                    if ui.button("‹").clicked() {
                        self.pan_timeline(-0.5);
                    }
                    if ui.button("›").clicked() {
                        self.pan_timeline(0.5);
                    }
                    if ui.button("全天").clicked() {
                        self.reset_timeline_view();
                    }
                    let before_center_view_end = self.timeline_view_start
                        + Duration::milliseconds((self.timeline_view_span * 1000.0).round() as i64);
                    let playhead = self.cursor_time();
                    if (playhead < self.timeline_view_start || playhead > before_center_view_end)
                        && ui.small_button("回到播放头").clicked()
                    {
                        self.center_timeline_on_playhead();
                    }
                    let view_end = self.timeline_view_start
                        + Duration::milliseconds((self.timeline_view_span * 1000.0).round() as i64);
                    ui.label(
                        RichText::new(format!(
                            "{} — {}",
                            format_view_time(self.timeline_view_start, self.selected_date),
                            format_view_time(view_end, self.selected_date)
                        ))
                        .small()
                        .weak(),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            RichText::new(
                                self.media_root
                                    .file_name()
                                    .unwrap_or_default()
                                    .to_string_lossy(),
                            )
                            .weak(),
                        );
                    });
                });

                let width = ui.available_width();
                let axis_width = (width - 142.0).max(80.0);
                let axis_ticks = timeline_ticks(
                    self.timeline_view_start,
                    self.timeline_view_span,
                    self.selected_date,
                    axis_width,
                );
                let mut seek_to = None;
                let mut commit_seek = false;
                let mut pan_to = None;
                let mut wheel_zoom = 1.0_f64;
                let mut drag_gesture = false;

                ui.horizontal(|ui| {
                    ui.allocate_ui_with_layout(
                        Vec2::new(138.0, 20.0),
                        egui::Layout::left_to_right(egui::Align::Center),
                        |ui| {
                            ui.spacing_mut().item_spacing.x = 2.0;
                            if ui
                                .add_sized([38.0, 20.0], egui::Button::new("−10s").small())
                                .on_hover_text("后退 10 秒（←）")
                                .clicked()
                            {
                                self.move_playhead(-10.0);
                            }
                            if ui
                                .add_sized(
                                    [42.0, 20.0],
                                    egui::Button::new(if self.playing { "❚❚" } else { "▶" })
                                        .small(),
                                )
                                .on_hover_text(if self.playing {
                                    "暂停（空格）"
                                } else {
                                    "播放（空格）"
                                })
                                .clicked()
                            {
                                self.toggle_playing();
                            }
                            if ui
                                .add_sized([38.0, 20.0], egui::Button::new("+10s").small())
                                .on_hover_text("前进 10 秒（→）")
                                .clicked()
                            {
                                self.move_playhead(10.0);
                            }
                        },
                    );
                    let (axis_rect, _) = ui.allocate_exact_size(
                        Vec2::new((width - 142.0).max(80.0), 17.0),
                        Sense::hover(),
                    );
                    let painter = ui.painter_at(axis_rect);
                    for (fraction, label) in &axis_ticks {
                        let x = axis_rect.left() + axis_rect.width() * *fraction;
                        let align = if *fraction <= 0.02 {
                            egui::Align2::LEFT_TOP
                        } else if *fraction >= 0.98 {
                            egui::Align2::RIGHT_TOP
                        } else {
                            egui::Align2::CENTER_TOP
                        };
                        painter.line_segment(
                            [
                                Pos2::new(x, axis_rect.top() + 12.0),
                                Pos2::new(x, axis_rect.bottom()),
                            ],
                            Stroke::new(1.0_f32, Color32::from_gray(90)),
                        );
                        painter.text(
                            Pos2::new(x, axis_rect.top()),
                            align,
                            label,
                            egui::FontId::proportional(10.0),
                            Color32::from_gray(175),
                        );
                    }
                });

                for lane in 0..4 {
                    ui.horizontal(|ui| {
                        let label = self
                            .catalog
                            .as_ref()
                            .map(|catalog| catalog.lane_label(lane))
                            .unwrap_or_else(|| format!("画面 {}", lane + 1));
                        ui.add_sized(
                            [138.0, 19.0],
                            egui::Label::new(RichText::new(label).small()),
                        );
                        let (rect, response) = ui.allocate_exact_size(
                            Vec2::new((width - 142.0).max(80.0), 19.0),
                            Sense::click_and_drag(),
                        );
                        let pointer = response.interact_pointer_pos();
                        if response.drag_started() || response.dragged() || response.drag_stopped()
                        {
                            drag_gesture = true;
                        }
                        if response.drag_started()
                            && let Some(pointer) = pointer
                        {
                            let playhead = self.cursor_time();
                            let playhead_offset =
                                (playhead - self.timeline_view_start).num_milliseconds() as f64
                                    / 1000.0;
                            let playhead_x = rect.left()
                                + rect.width() * (playhead_offset / self.timeline_view_span) as f32;
                            let mode = if (pointer.x - playhead_x).abs() <= 10.0 {
                                TimelineDragMode::Seek
                            } else {
                                TimelineDragMode::Pan
                            };
                            if mode == TimelineDragMode::Seek {
                                self.cancel_read_ahead();
                            }
                            self.timeline_drag = Some(TimelineDrag {
                                mode,
                                origin_x: pointer.x,
                                origin_view_span: self.timeline_view_span,
                                origin_view_start: self.timeline_view_start,
                                track_rect: rect,
                            });
                        }
                        if response.dragged()
                            && let (Some(pointer), Some(drag)) =
                                (pointer, self.timeline_drag.as_ref())
                        {
                            match drag.mode {
                                TimelineDragMode::Pan => {
                                    let shift_secs = (drag.origin_x - pointer.x) as f64
                                        / drag.track_rect.width().max(1.0) as f64
                                        * drag.origin_view_span;
                                    pan_to = Some(
                                        drag.origin_view_start
                                            + Duration::milliseconds(
                                                (shift_secs * 1000.0).round() as i64
                                            ),
                                    );
                                }
                                TimelineDragMode::Seek => {
                                    seek_to = Some(timeline_time_at_x(
                                        pointer.x,
                                        drag.track_rect,
                                        drag.origin_view_start,
                                        drag.origin_view_span,
                                    ));
                                }
                            }
                        }
                        if response.drag_stopped() {
                            if let Some(drag) = self.timeline_drag.take()
                                && drag.mode == TimelineDragMode::Seek
                            {
                                if let Some(pointer) = pointer {
                                    seek_to = Some(timeline_time_at_x(
                                        pointer.x,
                                        drag.track_rect,
                                        drag.origin_view_start,
                                        drag.origin_view_span,
                                    ));
                                } else {
                                    seek_to = Some(self.cursor_time());
                                }
                                commit_seek = true;
                            }
                        } else if response.clicked()
                            && self.timeline_drag.is_none()
                            && let Some(pointer) = pointer
                        {
                            seek_to = Some(timeline_time_at_x(
                                pointer.x,
                                rect,
                                self.timeline_view_start,
                                self.timeline_view_span,
                            ));
                            commit_seek = true;
                        }
                        if response.hovered() {
                            let scroll_y = ui.input(|input| input.smooth_scroll_delta.y);
                            if scroll_y > 0.0 {
                                wheel_zoom = 0.8;
                            } else if scroll_y < 0.0 {
                                wheel_zoom = 1.25;
                            }
                        }
                        if response.hovered()
                            && let Some(pointer) = response.hover_pos()
                        {
                            let target = timeline_time_at_x(
                                pointer.x,
                                rect,
                                self.timeline_view_start,
                                self.timeline_view_span,
                            );
                            response.on_hover_text_at_pointer(format!(
                                "点击后定位到 {}",
                                target.format("%Y-%m-%d %H:%M:%S")
                            ));
                        }
                        let lane_view_end = self.timeline_view_start
                            + Duration::milliseconds(
                                (self.timeline_view_span * 1000.0).round() as i64
                            );
                        let painter = ui.painter_at(rect);
                        painter.rect_filled(rect, 3.0, Color32::from_rgb(30, 34, 41));
                        for (fraction, _) in &axis_ticks {
                            let x = rect.left() + rect.width() * *fraction;
                            painter.line_segment(
                                [Pos2::new(x, rect.top()), Pos2::new(x, rect.bottom())],
                                Stroke::new(1.0_f32, Color32::from_gray(55)),
                            );
                        }
                        if let Some(catalog) = &self.catalog {
                            for segment in &catalog.lanes[lane] {
                                let start = segment.start.max(self.timeline_view_start);
                                let end = segment.end().min(lane_view_end);
                                if end <= start {
                                    continue;
                                }
                                let start_offset =
                                    (start - self.timeline_view_start).num_milliseconds() as f64
                                        / 1000.0;
                                let end_offset = (end - self.timeline_view_start).num_milliseconds()
                                    as f64
                                    / 1000.0;
                                let x0 = rect.left()
                                    + rect.width()
                                        * (start_offset / self.timeline_view_span) as f32;
                                let x1 = rect.left()
                                    + rect.width() * (end_offset / self.timeline_view_span) as f32;
                                let segment_rect = Rect::from_min_max(
                                    Pos2::new(x0, rect.top() + 2.0),
                                    Pos2::new(x1.max(x0 + 1.0), rect.bottom() - 2.0),
                                );
                                let color = if self.active_segments[lane]
                                    .as_ref()
                                    .is_some_and(|active| active.path == segment.path)
                                {
                                    Color32::from_rgb(48, 170, 125)
                                } else {
                                    Color32::from_rgb(54, 124, 176)
                                };
                                painter.rect_filled(segment_rect, 2.0, color);
                            }
                        }
                        let playhead = self.cursor_time();
                        if (self.timeline_view_start..=lane_view_end).contains(&playhead) {
                            let playhead_offset =
                                (playhead - self.timeline_view_start).num_milliseconds() as f64
                                    / 1000.0;
                            let play_x = rect.left()
                                + rect.width() * (playhead_offset / self.timeline_view_span) as f32;
                            painter.line_segment(
                                [
                                    Pos2::new(play_x, rect.top() - 1.0),
                                    Pos2::new(play_x, rect.bottom() + 1.0),
                                ],
                                Stroke::new(1.5_f32, Color32::YELLOW),
                            );
                            painter.add(egui::Shape::convex_polygon(
                                vec![
                                    Pos2::new(play_x - 5.0, rect.top()),
                                    Pos2::new(play_x + 5.0, rect.top()),
                                    Pos2::new(play_x, rect.top() + 6.0),
                                ],
                                Color32::YELLOW,
                                Stroke::NONE,
                            ));
                        }
                    });
                }
                if let Some(view_start) = pan_to {
                    self.timeline_view_start = view_start;
                    self.timeline_follow_playhead = false;
                }
                if let Some(position) = seek_to {
                    if commit_seek {
                        self.timeline_follow_playhead = true;
                    }
                    self.set_cursor_time(position);
                    if commit_seek {
                        self.load_at_cursor();
                    }
                }
                if wheel_zoom != 1.0 && !drag_gesture {
                    self.zoom_timeline(wheel_zoom);
                }
            });
    }

    fn render_lane_panel(
        &mut self,
        ui: &mut egui::Ui,
        lane: usize,
        video_size: Vec2,
        retry_lane: &mut Option<usize>,
        maximize_request: &mut Option<Option<usize>>,
    ) {
        ui.horizontal(|ui| {
            let label = self
                .catalog
                .as_ref()
                .map(|catalog| catalog.lane_label(lane))
                .unwrap_or_else(|| format!("画面 {}", lane + 1));
            ui.label(RichText::new(label).strong());
            let state = self
                .players
                .get(lane)
                .map(MpvPlayer::status)
                .unwrap_or_default();
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let is_maximized = self.maximized_lane == Some(lane);
                let can_maximize = is_maximized
                    || (!self.loading_batch_active()
                        && (self.pane_load_states[lane] == PaneLoadState::Ready
                            || self.has_displayed_frame[lane]));
                if ui
                    .add_enabled(
                        can_maximize,
                        egui::Button::new(if is_maximized { "还原" } else { "放大" }).small(),
                    )
                    .clicked()
                {
                    *maximize_request = Some(if is_maximized { None } else { Some(lane) });
                }
                if ui
                    .small_button("重置画面")
                    .on_hover_text("滚轮放大/缩小，左键拖动画面；重置恢复完整画面")
                    .clicked()
                    && let Some(player) = self.players.get(lane)
                {
                    player.reset_video_view();
                }
                if state.video_view.zoom.abs() > 0.01 {
                    ui.label(format!("{:.2}×", 2.0_f64.powf(state.video_view.zoom)))
                        .on_hover_text("当前画面缩放倍率");
                }
                if self.dual_mpv_preload_enabled {
                    ui.colored_label(Color32::LIGHT_BLUE, self.dual_mpv_lane_status(lane))
                        .on_hover_text("显示本路下一录像片段的双 MPV 与系统文件预读状态");
                }
                let audio_response = ui.selectable_label(self.audio_lane == Some(lane), "独听");
                let audio_clicked = audio_response.clicked();
                if !self.audio_decoding_enabled() {
                    audio_response.on_hover_text(format!(
                        "当前 {:.2}× 达到音频停用阈值 {:.0}×，MPV 不解码音轨。此处仍可选择独听声道，降速后自动恢复。",
                        self.speed, self.high_speed_audio_threshold
                    ));
                }
                if audio_clicked {
                    let next = (self.audio_lane != Some(lane)).then_some(lane);
                    self.set_audio_lane(next);
                }
                if self.pane_load_states[lane] == PaneLoadState::Failed
                    && self.has_displayed_frame[lane]
                    && ui.small_button("重试").clicked()
                {
                    *retry_lane = Some(lane);
                }
                ui.label(pane_state_label(
                    self.pane_load_states[lane],
                    &state,
                    self.has_displayed_frame[lane],
                ));
                if self.pane_load_states[lane] == PaneLoadState::Loading {
                    ui.add(
                        egui::Spinner::new()
                            .size(15.0)
                            .color(Color32::from_rgb(72, 190, 255)),
                    );
                }
            });
        });

        let (rect, _) = ui.allocate_exact_size(video_size, Sense::hover());
        ui.painter().rect_filled(rect, 2.0, Color32::BLACK);
        let retaining_frame = self.has_displayed_frame[lane]
            && matches!(
                self.pane_load_states[lane],
                PaneLoadState::Loading | PaneLoadState::Failed | PaneLoadState::GapHold
            );
        let placeholder = if retaining_frame {
            ""
        } else {
            match self.pane_load_states[lane] {
                PaneLoadState::Loading => "正在读取录像片段…",
                PaneLoadState::Failed => "定位超时",
                PaneLoadState::Empty => "该时刻没有录像",
                PaneLoadState::Ready => "",
                PaneLoadState::GapHold => "",
            }
        };
        if self.pane_load_states[lane] == PaneLoadState::Loading && !retaining_frame {
            egui::Spinner::new()
                .size(38.0)
                .color(Color32::from_rgb(72, 190, 255))
                .paint_at(
                    ui,
                    Rect::from_center_size(
                        Pos2::new(rect.center().x, rect.center().y - 18.0),
                        Vec2::splat(42.0),
                    ),
                );
            ui.painter().text(
                Pos2::new(rect.center().x, rect.center().y + 24.0),
                egui::Align2::CENTER_CENTER,
                placeholder,
                egui::FontId::proportional(14.0),
                Color32::from_gray(190),
            );
        } else if !placeholder.is_empty() {
            ui.painter().text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                placeholder,
                egui::FontId::proportional(14.0),
                if self.pane_load_states[lane] == PaneLoadState::Failed {
                    Color32::LIGHT_RED
                } else {
                    Color32::from_gray(145)
                },
            );
        }
        if self.pane_load_states[lane] == PaneLoadState::Failed && !self.has_displayed_frame[lane] {
            let retry_rect = Rect::from_center_size(
                Pos2::new(rect.center().x, rect.center().y + 25.0),
                Vec2::new(78.0, 25.0),
            );
            if ui.put(retry_rect, egui::Button::new("重试本路")).clicked() {
                *retry_lane = Some(lane);
            }
        }
        self.pane_rects[lane] = Some(rect);
    }

    fn render_video_grid(&mut self, ctx: &egui::Context) {
        self.pane_rects = std::array::from_fn(|_| None);
        let mut retry_lane = None;
        let mut maximize_request = None;
        egui::CentralPanel::default().show(ctx, |ui| {
            let spacing = 8.0;
            let available = ui.available_size();
            if let Some(lane) = self.maximized_lane {
                self.render_lane_panel(
                    ui,
                    lane,
                    Vec2::new(available.x, (available.y - 25.0).max(70.0)),
                    &mut retry_lane,
                    &mut maximize_request,
                );
            } else {
                let cell_width = ((available.x - spacing) / 2.0).max(150.0);
                let cell_height = ((available.y - spacing) / 2.0).max(110.0);
                for row in 0..2 {
                    ui.horizontal(|ui| {
                        for column in 0..2 {
                            let lane = row * 2 + column;
                            ui.allocate_ui_with_layout(
                                Vec2::new(cell_width, cell_height),
                                egui::Layout::top_down(egui::Align::Min),
                                |ui| {
                                    self.render_lane_panel(
                                        ui,
                                        lane,
                                        Vec2::new(cell_width, (cell_height - 25.0).max(70.0)),
                                        &mut retry_lane,
                                        &mut maximize_request,
                                    );
                                },
                            );
                            if column == 0 {
                                ui.add_space(spacing);
                            }
                        }
                    });
                    if row == 0 {
                        ui.add_space(spacing);
                    }
                }
            }
        });
        if let Some(lane) = maximize_request {
            self.set_maximized_lane(lane);
        }
        if let Some(lane) = retry_lane {
            self.retry_lane(lane);
        }
    }

    fn place_native_surfaces(&self, ctx: &egui::Context) {
        let Some(surface) = &self.surface else {
            return;
        };
        let pixels_per_point = ctx.pixels_per_point();
        let mut mouse_panes = [None; 4];
        for (lane, rect) in self.pane_rects.iter().enumerate() {
            if let Some(rect) = rect {
                for slot in 0..2 {
                    surface.place(lane, slot, *rect, pixels_per_point);
                }
            }
            let visible = rect.is_some()
                && self
                    .maximized_lane
                    .is_none_or(|maximized| maximized == lane)
                && (self.pane_load_states[lane] == PaneLoadState::Ready
                    || (self.has_displayed_frame[lane]
                        && matches!(
                            self.pane_load_states[lane],
                            PaneLoadState::Loading | PaneLoadState::Failed | PaneLoadState::GapHold
                        )));
            if visible {
                mouse_panes[lane] = *rect;
            }
            for slot in 0..2 {
                surface.set_visible(
                    lane,
                    slot,
                    slot == self.active_player_slots[lane] && visible,
                );
            }
        }
        surface.set_mouse_panes(mouse_panes, pixels_per_point);
    }

    fn save_playback_position(&self) {
        let position = if self.playing {
            self.estimated_cursor_time()
        } else {
            self.cursor_time()
        };
        let state = PlaybackPositionState {
            version: 1,
            media_root: media_root_key(&self.media_root),
            position,
            custom_speed_input: self.custom_speed_input.clone(),
            dual_mpv_preload_enabled: self.dual_mpv_preload_enabled,
            dual_mpv_preload_seconds: self.dual_mpv_preload_seconds,
            magnified_skip_threshold: self.magnified_skip_threshold,
            four_pane_skip_threshold: self.four_pane_skip_threshold,
            audio_volume_percent: self.audio_volume_percent,
            high_speed_audio_disable: self.high_speed_audio_disable,
            high_speed_audio_threshold: self.high_speed_audio_threshold,
        };
        let Ok(bytes) = serde_json::to_vec_pretty(&state) else {
            return;
        };
        let state_dir = self.project_root.join(".cache");
        if fs::create_dir_all(&state_dir).is_err() {
            return;
        }
        let state_path = state_dir.join("playback-position.json");
        let temporary_path = state_dir.join("playback-position.json.tmp");
        if fs::write(&temporary_path, &bytes).is_err() {
            return;
        }
        if fs::rename(&temporary_path, &state_path).is_err() {
            let _ = fs::write(&state_path, bytes);
            let _ = fs::remove_file(temporary_path);
        }
    }
}

impl eframe::App for PlayerApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if self.maximized_lane.is_some() && ctx.input(|input| input.key_pressed(egui::Key::Escape))
        {
            self.set_maximized_lane(None);
        }
        self.ensure_players();
        self.handle_playback_shortcuts(ctx);
        self.apply_native_mouse_inputs();
        self.receive_scan();
        self.advance_lane_loads();
        self.expire_gap_holds();
        self.update_dual_mpv_preloads();
        self.update_playback_sync();
        self.update_read_ahead();
        self.render_toolbar(ctx);
        self.render_timeline(ctx);
        self.render_video_grid(ctx);
        self.place_native_surfaces(ctx);
        ctx.request_repaint_after(self.playback_repaint_delay());
    }
}

impl Drop for PlayerApp {
    fn drop(&mut self) {
        self.save_playback_position();
        self.active_lane_loads = std::array::from_fn(|_| None);
        self.read_ahead.take();
        if let Some(surface) = &self.surface {
            for lane in 0..4 {
                for slot in 0..2 {
                    surface.set_visible(lane, slot, false);
                }
            }
        }
        for standby in &mut self.standby_players {
            drop(standby.take());
        }
        for player in &self.players {
            player.terminate();
        }
    }
}

fn media_root_key(root: &Path) -> String {
    fs::canonicalize(root)
        .unwrap_or_else(|_| root.to_path_buf())
        .to_string_lossy()
        .to_lowercase()
}

fn load_playback_state(project_root: &Path, media_root: &Path) -> Option<PlaybackPositionState> {
    let path = project_root.join(".cache").join("playback-position.json");
    let bytes = fs::read(path).ok()?;
    let state: PlaybackPositionState = serde_json::from_slice(&bytes).ok()?;
    (state.version == 1 && state.media_root == media_root_key(media_root)).then_some(state)
}

fn decoder_label(status: &PlayerStatus) -> RichText {
    match status.hwdec.as_deref() {
        Some("no") => RichText::new("软件解码").color(Color32::LIGHT_GRAY).small(),
        Some(decoder) if !decoder.is_empty() => RichText::new(format!("硬解 {decoder}"))
            .color(Color32::LIGHT_GREEN)
            .small(),
        None if status.connected => RichText::new("等待解码器状态")
            .color(Color32::LIGHT_BLUE)
            .small(),
        _ => RichText::new("正在连接 mpv…").color(Color32::GRAY).small(),
    }
}

fn pane_state_label(
    state: PaneLoadState,
    status: &PlayerStatus,
    has_displayed_frame: bool,
) -> RichText {
    match state {
        PaneLoadState::Loading if has_displayed_frame => RichText::new("定位中 · 暂留上一帧")
            .color(Color32::LIGHT_BLUE)
            .small(),
        PaneLoadState::Loading => RichText::new("正在读取").color(Color32::LIGHT_BLUE).small(),
        PaneLoadState::Failed if has_displayed_frame => RichText::new("定位超时 · 暂留上一帧")
            .color(Color32::LIGHT_RED)
            .small(),
        PaneLoadState::Failed => RichText::new("定位超时").color(Color32::LIGHT_RED).small(),
        PaneLoadState::GapHold => RichText::new("无录像 · 暂留上一帧")
            .color(Color32::LIGHT_BLUE)
            .small(),
        PaneLoadState::Empty => RichText::new("无录像").color(Color32::GRAY).small(),
        PaneLoadState::Ready => decoder_label(status),
    }
}

fn same_windows_path(expected: &Path, actual: &str) -> bool {
    fn normalize(value: &str) -> String {
        let value = value.replace('/', "\\").to_lowercase();
        value.strip_prefix("\\\\?\\").unwrap_or(&value).to_string()
    }
    normalize(&expected.to_string_lossy()) == normalize(actual)
}

fn same_video_view(left: VideoViewState, right: VideoViewState) -> bool {
    (left.zoom - right.zoom).abs() < 0.01
        && (left.align_x - right.align_x).abs() < 0.01
        && (left.align_y - right.align_y).abs() < 0.01
        && (left.pan_x - right.pan_x).abs() < 0.01
        && (left.pan_y - right.pan_y).abs() < 0.01
}

fn format_time(seconds: f64) -> String {
    let total = seconds.clamp(0.0, 86_399.999).floor() as u32;
    format!(
        "{:02}:{:02}:{:02}",
        total / 3600,
        total / 60 % 60,
        total % 60
    )
}

fn first_of_month(date: NaiveDate) -> NaiveDate {
    NaiveDate::from_ymd_opt(date.year(), date.month(), 1).unwrap_or(date)
}

fn format_view_time(time: NaiveDateTime, selected_date: NaiveDate) -> String {
    if time.date() == selected_date {
        time.format("%H:%M").to_string()
    } else if time.year() != selected_date.year() {
        time.format("%Y-%m-%d %H:%M").to_string()
    } else {
        time.format("%m-%d %H:%M").to_string()
    }
}

fn timeline_time_at_x(
    x: f32,
    track_rect: Rect,
    view_start: NaiveDateTime,
    view_span_secs: f64,
) -> NaiveDateTime {
    let fraction = ((x - track_rect.left()) / track_rect.width().max(1.0)).clamp(0.0, 1.0);
    view_start + Duration::milliseconds((fraction as f64 * view_span_secs * 1000.0).round() as i64)
}

fn timeline_ticks(
    view_start: NaiveDateTime,
    view_span_secs: f64,
    selected_date: NaiveDate,
    axis_width_points: f32,
) -> Vec<(f32, String)> {
    let base_step_secs = match view_span_secs {
        span if span >= 18.0 * 3600.0 => 2 * 3600,
        span if span >= 12.0 * 3600.0 => 2 * 3600,
        span if span >= 6.0 * 3600.0 => 3600,
        span if span >= 3.0 * 3600.0 => 30 * 60,
        span if span >= 3600.0 => 15 * 60,
        span if span >= 1800.0 => 5 * 60,
        _ => 60,
    };
    let base_tick_count = (view_span_secs / base_step_secs as f64).ceil() as usize + 1;
    let max_tick_count = (axis_width_points / 68.0).floor().max(2.0) as usize;
    let step_multiplier = [1_usize, 2, 3, 5, 10, 15, 30, 60, 120]
        .into_iter()
        .find(|multiplier| base_tick_count.div_ceil(*multiplier) <= max_tick_count)
        .unwrap_or(120);
    let step_secs = base_step_secs * step_multiplier as i64;
    let seconds_from_midnight = view_start.time().num_seconds_from_midnight() as i64;
    let remainder = seconds_from_midnight.rem_euclid(step_secs);
    let offset_secs = if remainder == 0 {
        0
    } else {
        step_secs - remainder
    };
    let end = view_start + Duration::milliseconds((view_span_secs * 1000.0).round() as i64);
    let mut tick = view_start + Duration::seconds(offset_secs);
    let mut ticks = Vec::new();
    while tick <= end {
        let fraction = (tick - view_start).num_milliseconds() as f64 / (view_span_secs * 1000.0);
        ticks.push((fraction as f32, format_view_time(tick, selected_date)));
        tick += Duration::seconds(step_secs);
    }
    ticks
}
