#![windows_subsystem = "windows"]

#[cfg(test)]
mod against_old;
mod blitz_app;
mod blitz_view;
mod blocks;
mod cleartype;
mod clipboard;
mod convert;
mod edit;
mod export;
mod highlight;
mod fitting;
mod image_net;
mod joining;
mod markdown_out;
mod tables;
#[cfg(test)]
mod tests;
mod tiptap_dom;
mod typing;
mod words;

slint::include_modules!();

/// Refuses to put anything else in the place of a note.
fn not_a_note(output: &std::path::Path) -> Result<(), String> {
    let note = output.extension().is_some_and(|e| ["md", "txt"].iter().any(|n| e.eq_ignore_ascii_case(n)));
    if note { Err(format!("不能写入笔记文件 / Not written over a note: {}", output.display())) } else { Ok(()) }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args_os().collect();
    // Debug aid: what the highlighter makes of a file.
    if args.get(1).is_some_and(|a| a == "--hl-dump") {
        let arg = |i: usize| args.get(i).map(|a| a.to_string_lossy().into_owned()).unwrap_or_default();
        not_a_note(arg(4).as_ref())?;
        return Ok(highlight::dump(&arg(2), &arg(3), &arg(4))?);
    }
    // Debug aid: puts out a note without the window, `--export <in.md> <out.pdf|out.html>` or
    // `--print <in.md> <out> <printer that writes files>`.
    if args.get(1).is_some_and(|a| a == "--export" || a == "--print") && args.len() > 3 {
        let (input, output) = (std::path::Path::new(&args[2]), std::path::PathBuf::from(&args[3]));
        not_a_note(&output)?;
        let note = export::Note {
            blocks: blocks::Document::parse(std::fs::read_to_string(input)?).blocks,
            title: input.file_stem().unwrap_or_default().to_string_lossy().into_owned(),
            images: input.parent().map(|p| p.join("Images")),
            lang: mdnote_core::i18n::Lang::resolve("zh", ""),
        };
        if args[1] == "--print" {
            let name = args.get(4).map(|a| a.to_string_lossy()).unwrap_or_default();
            return export::Printer::named(&name, output).ok_or("no such printer")?.print(&note);
        }
        let bytes = match output.extension().is_some_and(|e| e == "html") {
            true => export::html(&note).into_bytes(),
            false => export::pdf(&note, export::LETTER, &Default::default())?.unwrap_or_default(),
        };
        return Ok(std::fs::write(output, bytes)?);
    }
    if blitz_app::prepare_update(&args) {
        return Ok(());
    }
    blitz_app::run(mdnote_core::platform::initial_file_from_args(&args))
}