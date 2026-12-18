//! Opening the window: a library missing at startup is an error, not a crash.

use std::any::Any;
use std::panic::{self, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// Runs `run`, which calls `started` once the window is up. A panic before that,
/// such as winit's when libxkbcommon-x11 is missing, comes back as an error with no
/// panic output. A panic after it, or on another thread, is a bug: it prints as usual.
pub fn catch_startup<T>(run: impl FnOnce(&dyn Fn()) -> T) -> Result<T, String> {
    let started = Arc::new(AtomicBool::new(false));
    let previous = Arc::new(panic::take_hook());
    let (up, report, caller) = (started.clone(), previous.clone(), std::thread::current().id());
    panic::set_hook(Box::new(move |info| {
        if up.load(Ordering::SeqCst) || std::thread::current().id() != caller {
            report(info);
        }
    }));
    let started_now = || started.store(true, Ordering::SeqCst);
    let ran = panic::catch_unwind(AssertUnwindSafe(|| run(&started_now)));
    drop(panic::take_hook());
    if let Ok(previous) = Arc::try_unwrap(previous) {
        panic::set_hook(previous);
    }
    match ran {
        Ok(value) => Ok(value),
        Err(payload) if !started.load(Ordering::SeqCst) => Err(startup_error(payload.as_ref())),
        Err(payload) => panic::resume_unwind(payload),
    }
}

/// The message for a panic before the window opened, naming what to install when it is known.
fn startup_error(payload: &(dyn Any + Send)) -> String {
    let text = payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("it stopped while starting");
    let text = text.trim_end_matches('.');
    let hint = if text.contains("libxkbcommon-x11") {
        "; install libxkbcommon-x11-0 (Debian, Ubuntu) or libxkbcommon (Homebrew)"
    } else {
        ""
    };
    format!("could not open the window: {text}{hint}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// The panic hook is global, so tests that change it take turns.
    static HOOK: Mutex<()> = Mutex::new(());

    fn hook() -> std::sync::MutexGuard<'static, ()> {
        HOOK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    #[test]
    fn a_missing_library_before_the_window_opens_is_an_error() {
        let _hook = hook();
        let ran = catch_startup(|_started| -> () { panic!("Library libxkbcommon-x11.so could not be loaded.") });
        assert_eq!(
            ran,
            Err("could not open the window: Library libxkbcommon-x11.so could not be loaded; \
                 install libxkbcommon-x11-0 (Debian, Ubuntu) or libxkbcommon (Homebrew)"
                .into())
        );
    }

    #[test]
    fn any_panic_before_the_window_opens_is_named() {
        let _hook = hook();
        let library = String::from("libGL.so.1");
        let ran = catch_startup(|_started| -> () { panic!("Library {library} could not be loaded.") });
        assert_eq!(ran, Err("could not open the window: Library libGL.so.1 could not be loaded".into()));
        let ran = catch_startup(|_started| -> () { panic::panic_any(7) });
        assert_eq!(ran, Err("could not open the window: it stopped while starting".into()));
    }

    #[test]
    fn a_window_that_opens_returns_its_result() {
        let _hook = hook();
        assert_eq!(
            catch_startup(|started| {
                started();
                "closed"
            }),
            Ok("closed")
        );
    }

    #[test]
    fn a_panic_after_the_window_opens_still_panics() {
        let _hook = hook();
        let ran = panic::catch_unwind(|| {
            catch_startup(|started| -> () {
                started();
                panic!("a bug in the window")
            })
        });
        let payload = ran.expect_err("the panic must reach the caller");
        assert_eq!(payload.downcast_ref::<&str>(), Some(&"a bug in the window"));
    }

    #[test]
    fn a_panic_on_another_thread_while_the_window_starts_is_still_reported() {
        let _hook = hook();
        let default = panic::take_hook();
        // A hook that records what it is asked to print, standing in for the one that prints.
        let reported = Arc::new(Mutex::new(Vec::new()));
        let seen = reported.clone();
        panic::set_hook(Box::new(move |info: &panic::PanicHookInfo| seen.lock().unwrap().push(info.to_string())));
        let ran = catch_startup(|_started| {
            let other = std::thread::spawn(|| panic!("a bug on another thread")).join();
            assert!(other.is_err(), "the other thread's panic must reach its caller");
        });
        assert_eq!(ran, Ok(()), "the thread that opens the window did not panic");
        panic::set_hook(default);
        let reported = reported.lock().unwrap();
        assert_eq!(reported.len(), 1, "the other thread's panic must still be printed: {reported:?}");
        assert!(reported[0].contains("a bug on another thread"), "{reported:?}");
    }

    #[test]
    fn the_previous_panic_behaviour_is_restored_once_the_window_has_started_or_failed() {
        let _hook = hook();
        let default = panic::take_hook();
        let reported = Arc::new(Mutex::new(Vec::new()));
        let seen = reported.clone();
        panic::set_hook(Box::new(move |info: &panic::PanicHookInfo| seen.lock().unwrap().push(info.to_string())));
        // A startup that fails, and one that opens: both must hand the previous hook back.
        let failed = catch_startup(|_started| -> () { panic!("no window") });
        assert!(failed.is_err());
        assert_eq!(
            catch_startup(|started| {
                started();
                "open"
            }),
            Ok("open")
        );
        // A panic now, on the calling thread, is the previous hook's to report.
        let after = panic::catch_unwind(|| panic!("after the window"));
        assert!(after.is_err());
        panic::set_hook(default);
        let reported = reported.lock().unwrap();
        assert!(
            !reported.iter().any(|line| line.contains("no window")),
            "a panic before the window opens is an error, not output: {reported:?}"
        );
        assert_eq!(
            reported.iter().filter(|line| line.contains("after the window")).count(),
            1,
            "the previous hook must be back once the window has started or failed: {reported:?}"
        );
    }
}
