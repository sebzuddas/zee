use std::path::{Path, PathBuf};

use anyhow::Result;
use futures::channel::oneshot;
use gpui::App;

/// Asks for one file, starting in `folder`.
pub fn choose_file(
    folder: Option<&Path>,
    accept: &str,
    cx: &App,
) -> oneshot::Receiver<Result<Option<PathBuf>>> {
    let (sender, receiver) = oneshot::channel();
    let options = gpui::PathPromptOptions {
        files: true,
        directories: false,
        multiple: false,
        prompt: Some(accept.to_owned().into()),
    };
    let chosen = workspace::choose_paths(folder, options, cx);
    cx.foreground_executor()
        .spawn(async move {
            let chosen = match chosen.await {
                Ok(chosen) => chosen.map(|paths| paths.and_then(|paths| paths.into_iter().next())),
                Err(error) => Err(error.into()),
            };
            if sender.send(chosen).is_err() {
                log::debug!("nobody waits for the file any more");
            }
        })
        .detach();
    receiver
}
