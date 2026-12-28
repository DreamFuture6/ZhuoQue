//! 临时 OLE 目标只沿共享边缘展开，确认交接后才取消源端拖放。
use super::*;
use crate::settings::kvm::input;
use std::{os::windows::ffi::OsStrExt, rc::Rc, sync::atomic::AtomicU8, time::Instant};
use windows::Win32::{
    System::SystemServices::{MK_LBUTTON, MODIFIERKEYS_FLAGS},
    UI::Shell::{DROPFILES, SHCreateDataObject, SHDoDragDrop},
};

#[implement(IDropTarget)]
struct Probe(Rc<Cell<Option<Vec<PathBuf>>>>);

impl IDropTarget_Impl for Probe_Impl {
    fn DragEnter(
        &self,
        data: Ref<IDataObject>,
        keys: MODIFIERKEYS_FLAGS,
        _: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> {
        let copy = unsafe { (*effect).0 & DROPEFFECT_COPY.0 != 0 };
        unsafe { *effect = DROPEFFECT_NONE };
        let mut paths = Vec::new();
        if copy
            && keys.contains(MK_LBUTTON)
            && let Some(data) = data.as_ref()
        {
            unsafe {
                if let Ok(mut medium) = data.GetData(&format(CF_HDROP.0)) {
                    if medium.tymed == TYMED_HGLOBAL.0 as u32 {
                        paths = paths_from_drop(medium.u.hGlobal.0).unwrap_or_default();
                    }
                    ReleaseStgMedium(&mut medium);
                }
                if paths.is_empty() && data.QueryGetData(&format(FORMATS.shell)) == S_OK {
                    paths = shell_items(data).unwrap_or_default();
                }
            }
        }
        self.0.set(Some(paths));
        Ok(())
    }

    fn DragOver(&self, _: MODIFIERKEYS_FLAGS, _: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        unsafe { *effect = DROPEFFECT_NONE };
        Ok(())
    }
    fn DragLeave(&self) -> Result<()> {
        Ok(())
    }
    fn Drop(
        &self,
        _: Ref<IDataObject>,
        keys: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> {
        self.DragOver(keys, pt, effect)
    }
}

fn probe_bounds((x, y): (i32, i32), screen: windows_sys::Win32::Foundation::RECT) -> RECT {
    let mut r = RECT {
        left: x,
        top: y,
        right: x + 1,
        bottom: y + 1,
    };
    // 允许斜向拖动时沿边滑行，向屏幕内仍只占一个像素。
    if x == screen.left || x == screen.right - 1 {
        r.top = (y - 128).max(screen.top);
        r.bottom = (y + 129).min(screen.bottom);
    } else if y == screen.top || y == screen.bottom - 1 {
        r.left = (x - 128).max(screen.left);
        r.right = (x + 129).min(screen.right);
    }
    r
}

pub(in crate::settings::kvm::clipboard) fn probe_drag(at: (i32, i32)) -> AppResult<Vec<PathBuf>> {
    if !input::left_drag() || input::drag_owner().is_none() {
        return Ok(Vec::new());
    }
    let Some(monitor) = crate::platform::display::monitor_at(at.0, at.1) else {
        return Ok(Vec::new());
    };
    let area = probe_bounds(at, monitor.rcMonitor);
    let inside =
        |p: POINT| (area.left..area.right).contains(&p.x) && (area.top..area.bottom).contains(&p.y);
    let _apartment = Apartment::open()?;
    let paths = Rc::new(Cell::new(None));
    let target: IDropTarget = Probe(paths.clone()).into();
    unsafe {
        let mut pt = POINT::default();
        GetCursorPos(&mut pt)?;
        if !inside(pt) {
            return Ok(Vec::new());
        }
        let hwnd = CreateWindowExW(
            WS_EX_NOACTIVATE | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED,
            w!("STATIC"),
            None,
            WS_POPUP,
            area.left,
            area.top,
            area.right - area.left,
            area.bottom - area.top,
            None,
            None,
            None,
            None,
        )?;
        let result = (|| -> AppResult<Vec<PathBuf>> {
            SetLayeredWindowAttributes(hwnd, COLORREF(0), 1, LWA_ALPHA)?;
            RegisterDragDrop(hwnd, &target)?;
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            // 只唤醒仍在边缘的 OLE 循环，不把指针拉回起点。
            GetCursorPos(&mut pt)?;
            if !inside(pt) || !input::left_drag() {
                return Ok(Vec::new());
            }
            let _ = SetCursorPos(pt.x, pt.y);
            let start = Instant::now();
            let mut msg = MSG::default();
            while start.elapsed() < Duration::from_millis(220) {
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&msg);
                }
                if let Some(v) = paths.take() {
                    return Ok(v);
                }
                GetCursorPos(&mut pt)?;
                if !inside(pt) || !input::left_drag() {
                    break;
                }
                thread::sleep(Duration::from_millis(4));
            }
            Ok(Vec::new())
        })();
        let _ = RevokeDragDrop(hwnd);
        let _ = DestroyWindow(hwnd);
        result
    }
}

pub(super) fn drop_medium(
    files: &drag::Files,
    source: &Source,
    action: &AtomicU8,
) -> Result<STGMEDIUM> {
    let paths = files.paths(source, action).map_err(|_e| {
        debug_log!("拖放文件读取失败：{_e}");
        STG_E_READFAULT
    })?;
    let mut words = Vec::new();
    for path in paths {
        words.extend(path.as_os_str().encode_wide().chain([0]));
    }
    words.push(0);
    let header = size_of::<DROPFILES>();
    global(header + 2 * words.len(), |buf| {
        unsafe {
            write_unaligned(
                buf.as_mut_ptr().cast::<DROPFILES>(),
                DROPFILES {
                    pFiles: header as u32,
                    fWide: true.into(),
                    ..Default::default()
                },
            );
        }
        for (out, word) in buf[header..].chunks_exact_mut(2).zip(words) {
            out.copy_from_slice(&word.to_le_bytes());
        }
        Ok(())
    })
}

#[implement(IDropSource)]
struct DragSource(Arc<AtomicU8>);

impl IDropSource_Impl for DragSource_Impl {
    fn QueryContinueDrag(&self, escape: BOOL, _: MODIFIERKEYS_FLAGS) -> HRESULT {
        if escape.as_bool() {
            self.0.store(drag::CANCEL, Relaxed);
        }
        match self.0.load(Relaxed) {
            drag::HELD => S_OK,
            drag::DROP => DRAGDROP_S_DROP,
            _ => DRAGDROP_S_CANCEL,
        }
    }
    fn GiveFeedback(&self, _: DROPEFFECT) -> HRESULT {
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

// 远端只有指针位置，系统不会在本线程收到真实的左键按压或释放。
// 只给当前 OLE 拖动循环补发移动消息，不向鼠标下的应用注入点击。
pub(in crate::settings::kvm::clipboard) fn wake_drag(thread: u32, held: bool) {
    let mut p = windows_sys::Win32::Foundation::POINT::default();
    if unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut p) } != 0 || !held {
        post_motion(thread, held, p);
    }
}

fn post_motion(thread: u32, held: bool, mut p: windows_sys::Win32::Foundation::POINT) {
    use windows_sys::Win32::{
        Graphics::Gdi::ScreenToClient,
        UI::WindowsAndMessaging::{
            GUITHREADINFO, GetGUIThreadInfo, GetWindowThreadProcessId, PostMessageW, WM_MOUSEMOVE,
        },
    };
    let mut info = GUITHREADINFO {
        cbSize: size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    unsafe {
        if thread == 0
            || GetGUIThreadInfo(thread, &mut info) == 0
            || info.hwndCapture.is_null()
            || GetWindowThreadProcessId(info.hwndCapture, std::ptr::null_mut()) != thread
            || ScreenToClient(info.hwndCapture, &mut p) == 0
        {
            return;
        }
        let pos = (p.x as u16 as isize) | ((p.y as u16 as isize) << 16);
        PostMessageW(
            info.hwndCapture,
            WM_MOUSEMOVE,
            if held { MK_LBUTTON.0 as usize } else { 0 },
            pos,
        );
    }
}

// Shell 需要可写的私有格式保存拖影。文件路径和流仍由原来的数据对象按需提供。
fn drag_data(
    source: Arc<Source>,
    files: Arc<drag::Files>,
    action: Arc<AtomicU8>,
) -> Result<IDataObject> {
    let inner: IDataObject = Data {
        source,
        drag: Some((files, action)),
    }
    .into();
    unsafe { SHCreateDataObject(None, None, &inner) }
}

pub(in crate::settings::kvm::clipboard) fn start_drag(
    source: Arc<Source>,
    files: Arc<drag::Files>,
    action: Arc<AtomicU8>,
) -> AppResult<()> {
    let _apartment = Apartment::open()?;
    let data = drag_data(source, files, action.clone())?;
    let driver: IDropSource = DragSource(action.clone()).into();
    unsafe {
        let effect = SHDoDragDrop(None, &data, &driver, DROPEFFECT_COPY)?;
        // 快速折返时上一个 OLE 循环可能尚未释放捕获。仅在仍按住且非 Esc 时重试一次。
        if effect == DROPEFFECT_NONE && action.load(Relaxed) == drag::HELD {
            thread::sleep(Duration::from_millis(25));
            if action.load(Relaxed) == drag::HELD {
                SHDoDragDrop(None, &data, &driver, DROPEFFECT_COPY)?;
            }
        }
    }
    Ok(())
}

#[test]
fn probe_follows_the_edge_but_never_expands_inward() {
    let monitor = windows_sys::Win32::Foundation::RECT {
        left: -1920,
        right: 0,
        top: -90,
        bottom: 990,
    };
    for x in [-1920, -1] {
        let r = probe_bounds((x, 120), monitor);
        assert_eq!((r.left, r.right), (x, x + 1));
        assert!(r.top < 30 && r.bottom > 210);
    }
    for y in [-90, 989] {
        let r = probe_bounds((-20, y), monitor);
        assert_eq!((r.top, r.bottom), (y, y + 1));
        assert!(r.left < -100 && r.right == 0);
    }
    let r = probe_bounds((-900, 300), monitor);
    assert_eq!((r.right - r.left, r.bottom - r.top), (1, 1));
}

#[test]
fn drag_wakes_its_own_capture_with_virtual_button_state() -> AppResult<()> {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
    unsafe {
        let hwnd = CreateWindowExW(
            WS_EX_NOACTIVATE,
            w!("STATIC"),
            None,
            WS_POPUP,
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            None,
            None,
        )?;
        SetCapture(hwnd.0);
        let mut states = Vec::new();
        for held in [true, false] {
            post_motion(GetCurrentThreadId(), held, Default::default());
            let mut message = MSG::default();
            if PeekMessageW(
                &mut message,
                Some(hwnd),
                WM_MOUSEMOVE,
                WM_MOUSEMOVE,
                PM_REMOVE,
            )
            .as_bool()
            {
                states.push(message.wParam.0);
            }
        }
        ReleaseCapture();
        DestroyWindow(hwnd)?;
        assert_eq!(states, [MK_LBUTTON.0 as usize, 0]);
    }
    Ok(())
}

#[test]
fn drop_object_provides_real_paths_and_escape_beats_release() -> AppResult<()> {
    let _apartment = Apartment::open()?;
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("上传.txt");
    std::fs::write(&path, "test")?;
    let mut local = Local::default();
    let mut items = Vec::new();
    local.collect(&path, dir.path(), &mut items, &mut 4096)?;
    let action = Arc::new(AtomicU8::new(drag::HELD));
    let data = drag_data(
        Arc::new(Source {
            offer: Offer { id: 19, items },
            origin: Origin::Local(local),
        }),
        Arc::default(),
        action.clone(),
    )?;
    let driver: IDropSource = DragSource(action.clone()).into();
    unsafe {
        let private = format(RegisterClipboardFormatW(w!("ZhuoQue.Test.DragImage")) as u16);
        let medium = global(4, |bytes| {
            bytes.copy_from_slice(&[1, 2, 3, 4]);
            Ok(())
        })?;
        data.SetData(&private, &medium, true)?;
        let mut stored = data.GetData(&private)?;
        ReleaseStgMedium(&mut stored);
        data.QueryGetData(&format(FORMATS.group)).ok()?;
        let mut content = format(FORMATS.contents);
        content.lindex = 0;
        let mut stream = data.GetData(&content)?;
        let mut bytes = [0u8; 4];
        let result = stream
            .u
            .pstm
            .as_ref()
            .unwrap()
            .Read(bytes.as_mut_ptr().cast(), 4, None);
        ReleaseStgMedium(&mut stream);
        assert_eq!(result, S_OK);
        assert_eq!(&bytes, b"test");
        let paths = Rc::new(Cell::new(None));
        let probe: IDropTarget = Probe(paths.clone()).into();
        let mut effect = DROPEFFECT_COPY;
        probe.DragEnter(&data, MK_LBUTTON, POINTL::default(), &mut effect)?;
        assert_eq!(paths.take().unwrap(), [path.clone()]);
        assert_eq!(effect, DROPEFFECT_NONE);
        let mut medium = data.GetData(&format(CF_HDROP.0))?;
        assert_eq!(paths_from_drop(medium.u.hGlobal.0)?, vec![path]);
        ReleaseStgMedium(&mut medium);
        assert_eq!(driver.QueryContinueDrag(false, MK_LBUTTON), S_OK);
        assert_eq!(driver.QueryContinueDrag(false, MODIFIERKEYS_FLAGS(0)), S_OK);
        action.store(drag::DROP, Relaxed);
        assert_eq!(
            driver.QueryContinueDrag(false, MODIFIERKEYS_FLAGS(0)),
            DRAGDROP_S_DROP
        );
        assert_eq!(
            driver.QueryContinueDrag(true, MK_LBUTTON),
            DRAGDROP_S_CANCEL
        );
        assert_eq!(
            driver.QueryContinueDrag(false, MODIFIERKEYS_FLAGS(0)),
            DRAGDROP_S_CANCEL
        );
    }
    Ok(())
}
