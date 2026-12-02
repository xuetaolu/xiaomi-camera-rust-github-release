use eframe::egui::Rect;
use std::{
    collections::VecDeque,
    ffi::c_void,
    ptr,
    sync::{Mutex, OnceLock},
};
use windows_sys::Win32::{
    Foundation::{HWND, POINT},
    Graphics::Gdi::ClientToScreen,
    System::LibraryLoader::GetModuleHandleW,
    UI::WindowsAndMessaging::{
        AppendMenuW, CallNextHookEx, CreatePopupMenu, CreateWindowExW, DestroyMenu, DestroyWindow,
        FindWindowW, IsChild, MF_STRING, MSLLHOOKSTRUCT, PostMessageW, SW_HIDE, SW_SHOW,
        SWP_NOACTIVATE, SWP_NOZORDER, SetForegroundWindow, SetWindowPos, SetWindowsHookExW,
        ShowWindow, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu,
        UnhookWindowsHookEx, WH_MOUSE_LL, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
        WM_MOUSEWHEEL, WM_NULL, WM_RBUTTONDOWN, WM_RBUTTONUP, WS_CHILD, WS_CLIPSIBLINGS,
        WindowFromPoint,
    },
};

const SS_BLACKRECT_STYLE: u32 = 0x0004;

#[derive(Clone, Copy, Debug)]
pub enum NativeMouseInput {
    Wheel {
        lane: usize,
        notches: f64,
    },
    DragStart {
        lane: usize,
        x: i32,
        y: i32,
        pane_width: i32,
        pane_height: i32,
    },
    DragMove {
        lane: usize,
        x: i32,
        y: i32,
    },
    DragEnd {
        lane: usize,
    },
    ContextMenu {
        lane: usize,
        x: i32,
        y: i32,
    },
}

#[derive(Clone, Copy)]
struct ScreenRect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

impl ScreenRect {
    fn contains(self, point: POINT) -> bool {
        point.x >= self.left && point.x < self.right && point.y >= self.top && point.y < self.bottom
    }

    fn width(self) -> i32 {
        (self.right - self.left).max(1)
    }

    fn height(self) -> i32 {
        (self.bottom - self.top).max(1)
    }
}

struct MouseHookState {
    parent_hwnd: usize,
    panes: [Option<ScreenRect>; 4],
    drag_lane: Option<usize>,
    right_click_lane: Option<usize>,
    events: VecDeque<NativeMouseInput>,
}

impl MouseHookState {
    fn new(parent_hwnd: HWND) -> Self {
        Self {
            parent_hwnd: parent_hwnd as usize,
            panes: [None; 4],
            drag_lane: None,
            right_click_lane: None,
            events: VecDeque::new(),
        }
    }

    fn push_event(&mut self, event: NativeMouseInput) {
        if let NativeMouseInput::DragMove { lane, .. } = event
            && let Some(NativeMouseInput::DragMove {
                lane: previous_lane,
                ..
            }) = self.events.back_mut()
            && *previous_lane == lane
        {
            self.events.pop_back();
        }
        if self.events.len() >= 256 {
            self.events.pop_front();
        }
        self.events.push_back(event);
    }

    fn lane_at(&self, point: POINT) -> Option<(usize, ScreenRect)> {
        self.panes.iter().enumerate().find_map(|(lane, rect)| {
            rect.filter(|rect| rect.contains(point))
                .map(|rect| (lane, rect))
        })
    }

    fn hit_belongs_to_player(&self, point: POINT) -> bool {
        let parent = self.parent_hwnd as HWND;
        if parent.is_null() {
            return false;
        }
        let hit = unsafe { WindowFromPoint(point) };
        !hit.is_null() && (hit == parent || unsafe { IsChild(parent, hit) } != 0)
    }
}

static MOUSE_HOOK_STATE: OnceLock<Mutex<Option<MouseHookState>>> = OnceLock::new();

pub struct NativeSurface {
    parent: HWND,
    panes: [[HWND; 2]; 4],
    mouse_hook: Option<*mut c_void>,
}

impl NativeSurface {
    pub fn try_create(title: &str) -> Option<Self> {
        let title = wide(title);
        let class = wide("STATIC");
        unsafe {
            let parent = FindWindowW(ptr::null(), title.as_ptr());
            if parent.is_null() {
                return None;
            }
            let instance = GetModuleHandleW(ptr::null());
            let mut panes = [[ptr::null_mut(); 2]; 4];
            for lane in 0..4 {
                for slot in 0..2 {
                    let label = wide(&format!("Rust mpv pane {} slot {}", lane + 1, slot + 1));
                    panes[lane][slot] = CreateWindowExW(
                        0,
                        class.as_ptr(),
                        label.as_ptr(),
                        WS_CHILD | WS_CLIPSIBLINGS | SS_BLACKRECT_STYLE,
                        0,
                        0,
                        1,
                        1,
                        parent,
                        ptr::null_mut(),
                        instance,
                        ptr::null::<c_void>(),
                    );
                    if panes[lane][slot].is_null() {
                        for created in panes
                            .iter()
                            .flat_map(|slots| slots.iter().copied())
                            .filter(|hwnd| !hwnd.is_null())
                        {
                            DestroyWindow(created);
                        }
                        return None;
                    }
                    ShowWindow(panes[lane][slot], if slot == 0 { SW_SHOW } else { SW_HIDE });
                }
            }

            let shared_state = MOUSE_HOOK_STATE.get_or_init(|| Mutex::new(None));
            if let Ok(mut state) = shared_state.lock() {
                *state = Some(MouseHookState::new(parent));
            }
            let mouse_hook =
                SetWindowsHookExW(WH_MOUSE_LL, Some(low_level_mouse_proc), instance, 0);
            let mouse_hook = if mouse_hook.is_null() {
                if let Ok(mut state) = shared_state.lock() {
                    *state = None;
                }
                None
            } else {
                Some(mouse_hook)
            };
            Some(Self {
                parent,
                panes,
                mouse_hook,
            })
        }
    }

    pub fn pane(&self, lane: usize, slot: usize) -> HWND {
        self.panes[lane][slot]
    }

    pub fn mouse_hook_available(&self) -> bool {
        self.mouse_hook.is_some()
    }

    pub fn place(&self, lane: usize, slot: usize, rect: Rect, pixels_per_point: f32) {
        let scale = pixels_per_point.max(1.0);
        let x = (rect.min.x * scale).round() as i32;
        let y = (rect.min.y * scale).round() as i32;
        let width = (rect.width() * scale).round().max(1.0) as i32;
        let height = (rect.height() * scale).round().max(1.0) as i32;
        unsafe {
            SetWindowPos(
                self.panes[lane][slot],
                ptr::null_mut(),
                x,
                y,
                width,
                height,
                SWP_NOACTIVATE | SWP_NOZORDER,
            );
        }
    }

    pub fn set_mouse_panes(&self, panes: [Option<Rect>; 4], pixels_per_point: f32) {
        if self.mouse_hook.is_none() {
            return;
        }
        let mut client_origin = POINT { x: 0, y: 0 };
        if unsafe { ClientToScreen(self.parent, &mut client_origin) } == 0 {
            return;
        }
        let scale = pixels_per_point.max(1.0);
        let screen_panes = panes.map(|rect| {
            rect.map(|rect| {
                let left = client_origin.x + (rect.min.x * scale).round() as i32;
                let top = client_origin.y + (rect.min.y * scale).round() as i32;
                let width = (rect.width() * scale).round().max(1.0) as i32;
                let height = (rect.height() * scale).round().max(1.0) as i32;
                ScreenRect {
                    left,
                    top,
                    right: left + width,
                    bottom: top + height,
                }
            })
        });
        if let Some(shared_state) = MOUSE_HOOK_STATE.get()
            && let Ok(mut state) = shared_state.lock()
            && let Some(state) = state.as_mut()
        {
            state.panes = screen_panes;
        }
    }

    pub fn take_mouse_inputs(&self) -> Vec<NativeMouseInput> {
        let Some(shared_state) = MOUSE_HOOK_STATE.get() else {
            return Vec::new();
        };
        let Ok(mut state) = shared_state.lock() else {
            return Vec::new();
        };
        state
            .as_mut()
            .map(|state| state.events.drain(..).collect())
            .unwrap_or_default()
    }

    pub fn show_locate_file_menu(&self, x: i32, y: i32) -> bool {
        unsafe {
            let menu = CreatePopupMenu();
            if menu.is_null() {
                return false;
            }
            let label = wide("在文件资源管理器中定位此文件");
            if AppendMenuW(menu, MF_STRING, 1, label.as_ptr()) == 0 {
                DestroyMenu(menu);
                return false;
            }
            SetForegroundWindow(self.parent);
            let command = TrackPopupMenu(
                menu,
                TPM_NONOTIFY | TPM_RETURNCMD | TPM_RIGHTBUTTON,
                x,
                y,
                0,
                self.parent,
                ptr::null(),
            );
            PostMessageW(self.parent, WM_NULL, 0, 0);
            DestroyMenu(menu);
            command == 1
        }
    }

    pub fn set_visible(&self, lane: usize, slot: usize, visible: bool) {
        unsafe {
            ShowWindow(
                self.panes[lane][slot],
                if visible { SW_SHOW } else { SW_HIDE },
            );
        }
    }
}

impl Drop for NativeSurface {
    fn drop(&mut self) {
        unsafe {
            if let Some(hook) = self.mouse_hook.take() {
                UnhookWindowsHookEx(hook);
            }
            if let Some(shared_state) = MOUSE_HOOK_STATE.get()
                && let Ok(mut state) = shared_state.lock()
            {
                *state = None;
            }
            for pane in self.panes.iter().flat_map(|slots| slots.iter().copied()) {
                if !pane.is_null() {
                    DestroyWindow(pane);
                }
            }
        }
    }
}

unsafe extern "system" fn low_level_mouse_proc(code: i32, wparam: usize, lparam: isize) -> isize {
    if code == 0 && lparam != 0 && unsafe { capture_video_mouse(wparam as u32, lparam) } {
        return 1;
    }
    unsafe { CallNextHookEx(ptr::null_mut(), code, wparam, lparam) }
}

unsafe fn capture_video_mouse(message: u32, lparam: isize) -> bool {
    let is_wheel = message == WM_MOUSEWHEEL;
    let is_left_down = message == WM_LBUTTONDOWN;
    let is_left_up = message == WM_LBUTTONUP;
    let is_right_down = message == WM_RBUTTONDOWN;
    let is_right_up = message == WM_RBUTTONUP;
    let is_move = message == WM_MOUSEMOVE;
    if !(is_wheel || is_left_down || is_left_up || is_right_down || is_right_up || is_move) {
        return false;
    }

    let mouse = unsafe { &*(lparam as *const MSLLHOOKSTRUCT) };
    let Some(shared_state) = MOUSE_HOOK_STATE.get() else {
        return false;
    };
    let Ok(mut shared_state) = shared_state.lock() else {
        return false;
    };
    let Some(state) = shared_state.as_mut() else {
        return false;
    };

    if is_left_up {
        if let Some(lane) = state.drag_lane.take() {
            state.push_event(NativeMouseInput::DragEnd { lane });
            return true;
        }
        return false;
    }
    if is_right_up {
        return state.right_click_lane.take().is_some();
    }
    if is_move {
        if let Some(lane) = state.drag_lane {
            state.push_event(NativeMouseInput::DragMove {
                lane,
                x: mouse.pt.x,
                y: mouse.pt.y,
            });
            return true;
        }
        return false;
    }

    if !state.hit_belongs_to_player(mouse.pt) {
        return false;
    }
    let Some((lane, rect)) = state.lane_at(mouse.pt) else {
        return false;
    };

    if is_right_down {
        state.right_click_lane = Some(lane);
        state.push_event(NativeMouseInput::ContextMenu {
            lane,
            x: mouse.pt.x,
            y: mouse.pt.y,
        });
        true
    } else if is_wheel {
        let raw_delta = ((mouse.mouseData >> 16) as u16) as i16;
        let notches = raw_delta as f64 / 120.0;
        if notches == 0.0 {
            return false;
        }
        state.push_event(NativeMouseInput::Wheel { lane, notches });
        true
    } else if is_left_down {
        state.drag_lane = Some(lane);
        state.push_event(NativeMouseInput::DragStart {
            lane,
            x: mouse.pt.x,
            y: mouse.pt.y,
            pane_width: rect.width(),
            pane_height: rect.height(),
        });
        true
    } else {
        false
    }
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn hwnd_value(hwnd: HWND) -> u32 {
    hwnd as usize as u32
}
