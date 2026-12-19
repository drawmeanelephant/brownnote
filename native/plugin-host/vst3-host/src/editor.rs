//! The native view belongs to the plugin helper, never to the audio process.
//! AppKit and all view callbacks run on the real process main thread.
#[cfg(target_os = "macos")]
pub use cocoa::{Editor, init, pump};

#[cfg(not(target_os = "macos"))]
pub use fallback::*;

#[cfg(not(target_os = "macos"))]
mod fallback {
    pub struct Editor;
    pub fn init() -> bool {
        false
    }
    pub fn pump() {}
    impl Editor {
        pub fn open(_: &vst3::ComPtr<crate::sys::IEditController>) -> Result<Self, String> {
            Err("Native VST3 editors require macOS".to_owned())
        }
        pub fn focus(&self) {}
        pub fn is_open(&self) -> bool {
            false
        }
    }
}

#[cfg(target_os = "macos")]
mod cocoa {
    use crate::{com::MAX_VIEW_EDGE, sys::*};
    use std::{
        cell::Cell,
        ffi::c_void,
        ptr,
        rc::{Rc, Weak},
    };
    use vst3::{Class, ComPtr, ComRef, ComWrapper};

    type Handle = *mut c_void;
    unsafe extern "C" {
        fn pthread_main_np() -> i32;
        fn bn_app_init() -> bool;
        fn bn_app_pump();
        fn bn_window_create(
            w: i32,
            h: i32,
            resizable: bool,
            plugin: Handle,
            focus: unsafe extern "C" fn(Handle, bool),
            resize: unsafe extern "C" fn(Handle, *mut i32, *mut i32, bool) -> bool,
        ) -> Handle;
        fn bn_window_parent(window: Handle) -> Handle;
        fn bn_window_resize(window: Handle, w: i32, h: i32);
        fn bn_window_show(window: Handle);
        fn bn_window_visible(window: Handle) -> bool;
        fn bn_window_destroy(window: Handle);
    }

    pub fn init() -> bool {
        // SAFETY: the bridge rejects secondary threads before touching AppKit.
        unsafe { bn_app_init() }
    }

    pub fn pump() {
        // SAFETY: an uninitialized app or a secondary thread is a no-op.
        unsafe { bn_app_pump() }
    }

    fn dimensions(rect: ViewRect) -> Option<(i32, i32)> {
        let w = rect.right.checked_sub(rect.left)?;
        let h = rect.bottom.checked_sub(rect.top)?;
        ((1..=MAX_VIEW_EDGE).contains(&w) && (1..=MAX_VIEW_EDGE).contains(&h)).then_some((w, h))
    }

    unsafe extern "C" fn focus(plugin: Handle, focused: bool) {
        // SAFETY: the bridge clears the delegate before releasing the view.
        if let Some(view) = unsafe { ComRef::<IPlugView>::from_raw(plugin.cast()) } {
            unsafe {
                view.onFocus(focused.into());
            }
        }
    }

    unsafe extern "C" fn resize(
        plugin: Handle,
        width: *mut i32,
        height: *mut i32,
        check: bool,
    ) -> bool {
        // SAFETY: both dimensions point into the delegate's stack frame.
        unsafe {
            let Some(view) = ComRef::<IPlugView>::from_raw(plugin.cast()) else {
                return false;
            };
            let mut rect = ViewRect {
                left: 0,
                top: 0,
                right: *width,
                bottom: *height,
            };
            if dimensions(rect).is_none() {
                return false;
            }
            if !check {
                return view.onSize(&mut rect) == kResultOk;
            }
            if view.checkSizeConstraint(&mut rect) != kResultOk {
                return false;
            }
            let Some((w, h)) = dimensions(rect) else {
                return false;
            };
            *width = w;
            *height = h;
            true
        }
    }

    struct Window {
        handle: Handle,
        view: ComPtr<IPlugView>,
        resizing: Cell<bool>,
        attached: Cell<bool>,
    }

    impl Drop for Window {
        fn drop(&mut self) {
            // SAFETY: only this owner consumes the retained AppKit reference.
            unsafe {
                if self.attached.get() {
                    self.view.removed();
                }
                self.view.setFrame(ptr::null_mut());
                bn_window_destroy(self.handle);
            }
        }
    }

    struct Frame(Weak<Window>);
    impl Class for Frame {
        type Interfaces = (IPlugFrame,);
    }
    impl IPlugFrameTrait for Frame {
        unsafe fn resizeView(&self, view: *mut IPlugView, size: *mut ViewRect) -> tresult {
            // SAFETY: check the main thread before upgrading the weak owner.
            if unsafe { pthread_main_np() } == 0 || size.is_null() {
                return kInvalidArgument;
            }
            let Some(window) = self.0.upgrade() else {
                return kResultFalse;
            };
            // SAFETY: the plugin lends its rect for the duration of this callback.
            let Some((w, h)) = dimensions(unsafe { *size }) else {
                return kInvalidArgument;
            };
            if window.view.as_ptr() != view || window.resizing.replace(true) {
                return kResultFalse;
            }
            // SAFETY: the window owns this exact view and the delegate suppresses
            // the associated resize notification so onSize is sent just once.
            let result = unsafe {
                bn_window_resize(window.handle, w, h);
                window.view.onSize(size)
            };
            window.resizing.set(false);
            result
        }
    }

    pub struct Editor {
        window: Rc<Window>,
        _frame: ComPtr<IPlugFrame>,
    }

    impl Editor {
        pub fn open(controller: &ComPtr<IEditController>) -> Result<Self, String> {
            // SAFETY: the main-thread check precedes all view calls. createView
            // transfers a reference. The Window owner detaches on every exit.
            unsafe {
                if pthread_main_np() == 0 {
                    return Err("Editor requires the main thread".into());
                }
                let view = ComPtr::from_raw(controller.createView(ViewType::kEditor))
                    .ok_or("Plugin has no native editor")?;
                if view.isPlatformTypeSupported(kPlatformTypeNSView) != kResultOk {
                    return Err("Plugin has no NSView editor".into());
                }
                let mut rect = ViewRect {
                    left: 0,
                    top: 0,
                    right: 0,
                    bottom: 0,
                };
                if view.getSize(&mut rect) != kResultOk {
                    return Err("Plugin refused its editor size".into());
                }
                let (w, h) = dimensions(rect).ok_or("Invalid editor dimensions")?;
                let handle = bn_window_create(
                    w,
                    h,
                    view.canResize() == kResultOk,
                    view.as_ptr().cast(),
                    focus,
                    resize,
                );
                if handle.is_null() {
                    return Err("AppKit window creation failed".into());
                }
                let window = Rc::new(Window {
                    handle,
                    view,
                    resizing: Cell::new(false),
                    attached: Cell::new(false),
                });
                let frame = ComWrapper::new(Frame(Rc::downgrade(&window)))
                    .to_com_ptr::<IPlugFrame>()
                    .ok_or("Cannot create VST3 frame")?;
                window.view.setFrame(frame.as_ptr());
                if window
                    .view
                    .attached(bn_window_parent(handle), kPlatformTypeNSView)
                    != kResultOk
                {
                    return Err("Plugin refused NSView attachment".into());
                }
                window.attached.set(true);
                let editor = Self {
                    window,
                    _frame: frame,
                };
                editor.focus();
                Ok(editor)
            }
        }

        pub fn focus(&self) {
            // SAFETY: the editor retains the main-thread window.
            unsafe {
                bn_window_show(self.window.handle);
            }
        }

        pub fn is_open(&self) -> bool {
            // SAFETY: the editor retains the main-thread window.
            unsafe { bn_window_visible(self.window.handle) }
        }
    }

    #[test]
    fn size_rejects_overflow_and_empty_views() {
        let mut rect = ViewRect {
            left: 1,
            top: 2,
            right: 101,
            bottom: 82,
        };
        assert_eq!(dimensions(rect), Some((100, 80)));
        rect.left = i32::MIN;
        assert_eq!(dimensions(rect), None);
        rect.left = rect.right;
        assert_eq!(dimensions(rect), None);
    }
}
