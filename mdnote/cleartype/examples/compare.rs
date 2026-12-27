//! Compares single glyphs with Chromium's.
//! `compare html > page.html`, a screenshot of that at some device scale factor, then
//! `compare page.png 1.5` prints how far off each row is.
use linebender_resource_handle::Blob;
use mdnote_cleartype::{Ink, font, glyph, place};
use skrifa::{FontRef, MetadataProvider, Tag};
use std::sync::Arc;

const TEXT: &str = "喜需量董曹西的永gQa&8";
const FONTS: &[(&str, &str, u32, i32)] = &[
    ("Microsoft YaHei UI", "msyh.ttc", 1, 400),
    ("Microsoft YaHei UI", "msyhbd.ttc", 1, 700),
    ("Segoe UI", "segoeui.ttf", 0, 400),
    ("Segoe UI", "seguisb.ttf", 0, 600),
    ("Cascadia Code", "CascadiaCode.ttf", 0, 400),
    ("Cascadia Code", "CascadiaCode.ttf", 0, 700),
];
const SIZES: &[f32] = &[12., 13., 14.4, 16., 30.4];
const COLORS: &[(&str, [u8; 3], [u8; 3])] = &[
    ("#37352f on #fff", [0x37, 0x35, 0x2f], [255; 3]),
    ("#8a8a86 on #fbfbfa", [0x8a, 0x8a, 0x86], [0xfb, 0xfb, 0xfa]),
    ("#fff on #2383e2", [255; 3], [0x23, 0x83, 0xe2]),
];
const ROW: usize = 48;
const COLUMN: usize = 40;

fn rows() -> impl Iterator<Item = (usize, usize, usize, usize)> {
    (0..FONTS.len())
        .flat_map(|f| (0..SIZES.len()).flat_map(move |s| (0..COLORS.len()).map(move |c| (f, s, c))))
        .enumerate()
        .map(|(row, (f, s, c))| (row, f, s, c))
}

/// Every column stands at another part of a pixel.
fn left(column: usize) -> f32 {
    (column * COLUMN) as f32 + 4. + column as f32 * 0.171875
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args[1] == "html" {
        println!("<!doctype html><meta charset=utf-8><style>body{{margin:0}}div{{position:absolute;left:0;width:600px;height:{ROW}px}}span{{position:absolute;top:0;line-height:{ROW}px;font-variant-ligatures:none}}</style>");
        for (row, f, s, c) in rows() {
            let (ink, paper) = COLORS[c].0.split_once(" on ").unwrap();
            print!("<div style=\"top:{}px;background:{paper};color:{ink};font:{} {}px '{}'\">", row * ROW, FONTS[f].3, SIZES[s], FONTS[f].0);
            for (i, ch) in TEXT.chars().enumerate() {
                print!("<span style=\"left:{}px\">{}</span>", left(i), if ch == '&' { "&amp;".into() } else { ch.to_string() });
            }
            println!("</div>");
        }
        return;
    }
    let scale: f32 = args[2].parse().unwrap();
    let mut reader = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(&args[1]).unwrap())).read_info().unwrap();
    let mut shot = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut shot).unwrap();
    let (bpp, width) = (info.color_type.samples(), info.width as usize);
    let (mut last, mut total, mut worst, mut count) = (usize::MAX, 0., 0, 0);
    let mut summary = Vec::new();
    for (row, f, s, c) in rows() {
        if f != last {
            last = f;
        }
        let bytes = std::fs::read(format!("C:/Windows/Fonts/{}", FONTS[f].1)).unwrap();
        let blob = Blob::new(Arc::new(bytes));
        let face = FontRef::from_index(blob.as_ref(), FONTS[f].2).unwrap();
        let coords: Vec<i16> =
            face.axes().location([(Tag::new(b"wght"), FONTS[f].3 as f32)]).coords().iter().map(|c| c.to_bits()).collect();
        let Some(id) = font(&blob, FONTS[f].2, &coords) else {
            println!("no font {f}");
            continue;
        };
        let (_, ink, paper) = COLORS[c];
        let ink = Ink::new([ink[0], ink[1], ink[2], 255], SIZES[s] * scale > 48.);
        let size = SIZES[s] * scale;
        let (top, bottom) = ((row * ROW) as f32 * scale, ((row + 1) * ROW) as f32 * scale);
        let (top, bottom) = (top.ceil() as usize, bottom.floor() as usize);
        let mut best = (f64::MAX, 0, 0, 0, 0);
        for baseline in top + (bottom - top) / 3..bottom {
            let (mut sum, mut most, mut over, mut n) = (0f64, 0, 0, 0);
            for (i, ch) in TEXT.chars().enumerate() {
                let Some(gid) = face.charmap().map(ch).filter(|g| g.to_u32() != 0) else { continue };
                let (x, step) = place(left(i) * scale);
                let picture = glyph(id, gid.to_u32() as u16, size, 0., step);
                let x0 = (left(i) * scale) as usize - 2;
                for y in top..bottom {
                    for px in x0..x0 + (COLUMN as f32 * scale) as usize - 3 {
                        let (gx, gy) = (px as i32 - x - picture.left, y as i32 - baseline as i32 - picture.top);
                        let inside = gx >= 0 && gy >= 0 && gx < picture.width as i32 && gy < picture.height as i32;
                        let mine = if inside {
                            let at = (gy as usize * picture.width + gx as usize) * 3;
                            ink.over(paper, picture.coverage[at..at + 3].try_into().unwrap())
                        } else {
                            paper
                        };
                        let at = (y * width + px) * bpp;
                        for k in 0..3 {
                            let e = (mine[k] as i32 - shot[at + k] as i32).abs();
                            sum += e as f64;
                            most = most.max(e);
                            over += (e > 16) as usize;
                        }
                        n += 1;
                    }
                }
            }
            if sum < best.0 {
                best = (sum, most, over, n, baseline - top);
            }
        }
        total += best.0;
        count += best.3;
        worst = worst.max(best.1);
        summary.push(format!("{} {} {}px {}: mean {:.3} max {} over16 {}", FONTS[f].0, FONTS[f].3, SIZES[s], COLORS[c].0, best.0 / best.3 as f64 / 3., best.1, best.2));
    }
    if args.len() > 3 {
        summary.iter().for_each(|s| println!("{s}"));
    }
    println!("{scale}: mean {:.3} max {worst}", total / count as f64 / 3.);
}
