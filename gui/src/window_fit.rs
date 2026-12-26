//! Keeps the window inside the screen when it opens: at a high display scale its preferred size can
//! be larger than the screen, with the close button outside.

use crate::AppWindow;
use slint::winit_030::{winit, WinitWindowAccessor};
use slint::ComponentHandle;
use winit::dpi::{PhysicalPosition, PhysicalSize};

/// Physical pixels: left, top, width, height.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Area {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

/// `window` moved into `screen`, and made smaller only where it is larger than it.
fn fit(window: Area, screen: Area) -> Area {
    let (w, h) = (window.w.min(screen.w), window.h.min(screen.h));
    Area {
        x: window.x.clamp(screen.x, screen.x + screen.w - w),
        y: window.y.clamp(screen.y, screen.y + screen.h - h),
        w,
        h,
    }
}

/// The part of the window's screen that it may use.
fn usable(window: &winit::window::Window) -> Option<Area> {
    let monitor = window.current_monitor()?;
    let (at, size) = (monitor.position(), monitor.size());
    let screen = Area {
        x: at.x,
        y: at.y,
        w: size.width as i32,
        h: size.height as i32,
    };
    #[cfg(windows)]
    if window.primary_monitor().as_ref() == Some(&monitor) {
        return Some(work_area().unwrap_or(screen));
    }
    Some(screen)
}

/// The primary screen without the taskbar.
#[cfg(windows)]
fn work_area() -> Option<Area> {
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::UI::WindowsAndMessaging::{SystemParametersInfoW, SPI_GETWORKAREA};
    let mut r = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    // SAFETY: SPI_GETWORKAREA writes one RECT to the pointer, which is valid for the call.
    let ok = unsafe { SystemParametersInfoW(SPI_GETWORKAREA, 0, (&raw mut r).cast(), 0) };
    (ok != 0).then_some(Area {
        x: r.left,
        y: r.top,
        w: r.right - r.left,
        h: r.bottom - r.top,
    })
}

pub(crate) fn install(app: &AppWindow) {
    let weak = app.as_weak();
    let _ = slint::spawn_local(async move {
        let Some(app) = weak.upgrade() else { return };
        let Ok(window) = app.window().winit_window().await else {
            return;
        };
        let (Ok(at), Some(screen)) = (window.outer_position(), usable(&window)) else {
            return;
        };
        let (outer, inner) = (window.outer_size(), window.inner_size());
        let now = Area {
            x: at.x,
            y: at.y,
            w: outer.width as i32,
            h: outer.height as i32,
        };
        let new = fit(now, screen);
        if (new.w, new.h) != (now.w, now.h) {
            let size = PhysicalSize::new(
                inner.width - (now.w - new.w) as u32,
                inner.height - (now.h - new.h) as u32,
            );
            let _ = window.request_inner_size(size);
        }
        if (new.x, new.y) != (now.x, now.y) {
            window.set_outer_position(PhysicalPosition::new(new.x, new.y));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: Area = Area {
        x: 0,
        y: 0,
        w: 2560,
        h: 1504,
    };

    #[test]
    fn a_window_larger_than_the_screen_shrinks_to_it() {
        let window = Area {
            x: 49,
            y: 49,
            w: 2586,
            h: 1591,
        };
        assert_eq!(fit(window, SCREEN), SCREEN);
    }

    #[test]
    fn a_window_that_fits_keeps_its_size() {
        let window = Area {
            x: 1500,
            y: 100,
            w: 1300,
            h: 800,
        };
        assert_eq!(fit(window, SCREEN), Area { x: 1260, ..window });
        let inside = Area { x: 100, ..window };
        assert_eq!(fit(inside, SCREEN), inside);
    }
}
