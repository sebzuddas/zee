//! Asks for files or folders. GPUI cannot say in which folder the dialog starts, and
//! macOS starts it in the folder that was used last, which can be any project's.

use std::path::{Path, PathBuf};

use anyhow::Result;
use futures::channel::oneshot;
use gpui::{App, PathPromptOptions};

/// Asks for files or folders, starting in `folder`.
#[cfg(all(target_os = "macos", not(any(test, feature = "test-support"))))]
pub fn choose_paths(
    folder: Option<&Path>,
    options: PathPromptOptions,
    cx: &App,
) -> oneshot::Receiver<Result<Option<Vec<PathBuf>>>> {
    use std::cell::Cell;

    use block2::RcBlock;
    use objc2::{ClassType as _, msg_send, rc::Retained};
    use objc2_app_kit::{NSModalResponse, NSModalResponseOK, NSOpenPanel};
    use objc2_foundation::{NSString, NSURL};

    let Some(folder) = folder.map(Path::to_owned) else {
        return cx.prompt_for_paths(options);
    };
    let (sender, receiver) = oneshot::channel();
    // Outside of the update that asks, because the dialog runs the event loop.
    cx.foreground_executor()
        .spawn(async move {
            // SAFETY: The foreground executor runs on the main thread. As in GPUI,
            // the message is sent by hand because AppKit can return nil here.
            let dialog: Option<Retained<NSOpenPanel>> =
                unsafe { msg_send![NSOpenPanel::class(), openPanel] };
            let Some(dialog) = dialog else {
                let failed = Err(anyhow::anyhow!("macOS could not open the file dialog"));
                if sender.send(failed).is_err() {
                    log::debug!("nobody waits for the files any more");
                }
                return;
            };
            dialog.setCanChooseFiles(options.files);
            dialog.setCanChooseDirectories(options.directories);
            dialog.setAllowsMultipleSelection(options.multiple);
            dialog.setCanCreateDirectories(true);
            dialog.setResolvesAliases(false);
            if let Some(prompt) = options.prompt {
                dialog.setPrompt(Some(&NSString::from_str(&prompt)));
            }
            if let Some(folder) = NSURL::from_directory_path(folder) {
                dialog.setDirectoryURL(Some(&folder));
            }
            let sender = Cell::new(Some(sender));
            let answered = RcBlock::new({
                let dialog = dialog.clone();
                move |response: NSModalResponse| {
                    let Some(sender) = sender.take() else {
                        return;
                    };
                    let chosen = (response == NSModalResponseOK).then(|| {
                        let urls = dialog.URLs();
                        urls.iter().filter_map(|url| url.to_file_path()).collect()
                    });
                    if sender.send(Ok(chosen)).is_err() {
                        log::debug!("nobody waits for the files any more");
                    }
                }
            });
            dialog.beginWithCompletionHandler(&answered);
        })
        .detach();
    receiver
}

/// Asks for files or folders.
#[cfg(not(all(target_os = "macos", not(any(test, feature = "test-support")))))]
pub fn choose_paths(
    _folder: Option<&Path>,
    options: PathPromptOptions,
    cx: &App,
) -> oneshot::Receiver<Result<Option<Vec<PathBuf>>>> {
    cx.prompt_for_paths(options)
}
