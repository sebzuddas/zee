use std::cell::RefCell;

use engineering_engine::EngineSession;
use gpui::{App, AsyncApp};
use objc2::{
    MainThreadMarker,
    encode::{Encode as _, Encoding},
    ffi::class_addMethod,
    runtime::{AnyClass, AnyObject, Imp, Sel},
    sel,
};
use objc2_app_kit::NSApplication;

const TERMINATE_CANCEL: usize = 0;
const TERMINATE_NOW: usize = 1;

struct Quitting {
    app: AsyncApp,
    ask: fn(&mut App),
}

thread_local! {
    static QUITTING: RefCell<Option<Quitting>> = const { RefCell::new(None) };
}

/// Asks about unsaved designs when macOS wants Zee to quit, for example from the
/// Dock or at logout. GPUI quits at once then. Text comes back after a restart,
/// but the changes of a design would be lost.
pub fn ask_before_quitting(ask: fn(&mut App), cx: &mut App) {
    let delegate = MainThreadMarker::new()
        .and_then(|marker| NSApplication::sharedApplication(marker).delegate());
    let Some(delegate) = delegate else {
        log::error!("macOS can quit Zee without a question about unsaved designs");
        return;
    };
    let app = cx.to_async();
    QUITTING.with_borrow_mut(|quitting| *quitting = Some(Quitting { app, ask }));

    let delegate: &AnyObject = delegate.as_ref();
    let class: *const AnyClass = delegate.class();
    let method: extern "C-unwind" fn(&AnyObject, Sel, *mut AnyObject) -> usize = should_terminate;
    debug_assert_eq!(usize::ENCODING, Encoding::ULongLong);
    // SAFETY: The class is that of a live object, and the types describe the
    // method: an unsigned integer from the object, the selector, and the sender.
    let is_added = unsafe {
        let method = std::mem::transmute::<
            extern "C-unwind" fn(&AnyObject, Sel, *mut AnyObject) -> usize,
            Imp,
        >(method);
        class_addMethod(
            class.cast_mut(),
            sel!(applicationShouldTerminate:),
            method,
            c"Q@:@".as_ptr(),
        )
    };
    if !is_added.as_bool() {
        log::error!("GPUI decides by itself now whether Zee can quit");
    }
}

extern "C-unwind" fn should_terminate(_: &AnyObject, _: Sel, _: *mut AnyObject) -> usize {
    if workspace::is_ready_to_quit() {
        return TERMINATE_NOW;
    }
    let quitting = QUITTING.with_borrow(|quitting| {
        let quitting = quitting.as_ref()?;
        Some((quitting.app.clone(), quitting.ask))
    });
    let Some((app, ask)) = quitting else {
        return TERMINATE_NOW;
    };
    let has_unsaved = app.update(|cx| {
        let mut sessions = EngineSession::all_open(cx).into_iter();
        let has_unsaved = sessions.any(|session| session.read(cx).has_unsaved_changes());
        if has_unsaved {
            cx.activate(true);
            cx.defer(ask);
        }
        has_unsaved
    });
    if has_unsaved {
        TERMINATE_CANCEL
    } else {
        TERMINATE_NOW
    }
}
