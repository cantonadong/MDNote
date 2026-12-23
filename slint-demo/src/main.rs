#![windows_subsystem = "windows"]

mod blitz_app;
mod blitz_view;
mod blocks;
mod clipboard;
mod convert;
mod edit;
mod highlight;
mod image_net;
mod markdown_out;
mod tables;
#[cfg(test)]
mod tests;
mod tiptap_dom;
mod typing;
mod words;

slint::include_modules!();

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args_os().collect();
    // Debug aid: what the highlighter makes of a file.
    if args.get(1).is_some_and(|a| a == "--hl-dump") {
        let arg = |i: usize| args.get(i).map(|a| a.to_string_lossy().into_owned()).unwrap_or_default();
        return Ok(highlight::dump(&arg(2), &arg(3), &arg(4))?);
    }
    if blitz_app::prepare_update(&args) {
        return Ok(());
    }
    blitz_app::run(mdnote_core::platform::initial_file_from_args(&args).filter(|p| p.is_file()))
}