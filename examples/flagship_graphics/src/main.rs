use image::{ImageBuffer, ImageFormat, Rgba};
use resvg::tiny_skia;
use resvg::usvg;
use std::hint::black_box;
use std::io::Cursor;
use std::time::Instant;

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut h = 0xcbf29ce484222325u64;
    for &b in bytes {
        h = (h ^ (b as u64)).wrapping_mul(0x100000001b3);
    }
    h
}

fn build_complex_svg() -> String {
    let mut s = String::from(
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1024 1024" width="1024" height="1024">
<defs>
  <linearGradient id="bg" x1="0" y1="0" x2="1" y2="1">
    <stop offset="0%" stop-color="#0b1020"/>
    <stop offset="50%" stop-color="#1e293b"/>
    <stop offset="100%" stop-color="#064e3b"/>
  </linearGradient>
  <radialGradient id="glow" cx="50%" cy="50%" r="50%">
    <stop offset="0%" stop-color="#34d399" stop-opacity="0.9"/>
    <stop offset="100%" stop-color="#3b82f6" stop-opacity="0.05"/>
  </radialGradient>
</defs>
<rect width="1024" height="1024" fill="url(#bg)"/>
"##,
    );
    for i in 0..180 {
        let a = (i as f64) * 0.174532925199;
        let r = 80.0 + (i as f64) * 2.3;
        let cx = 512.0 + r * a.cos();
        let cy = 512.0 + r * a.sin();
        let rad = 12.0 + ((i % 19) as f64) * 2.5;
        let op = 0.25 + ((i % 7) as f64) * 0.1;
        s.push_str(&format!(
            r##"<circle cx="{cx:.2}" cy="{cy:.2}" r="{rad:.2}" fill="url(#glow)" opacity="{op:.2}" stroke="#60a5fa" stroke-width="1.5"/>"##
        ));
    }
    for i in 0..80 {
        let y = 40.0 + (i as f64) * 12.0;
        let c1 = 220.0 + ((i * 37) % 240) as f64;
        let c2 = 760.0 - ((i * 29) % 240) as f64;
        s.push_str(&format!(
            r##"<path d="M 40 {y:.1} C {c1:.1} {:.1}, {c2:.1} {:.1}, 984 {y:.1}" fill="none" stroke="#f59e0b" stroke-width="2" opacity="0.35"/>"##,
            y - 60.0,
            y + 60.0
        ));
    }
    s.push_str("</svg>");
    s
}

fn main() {
    let svg_src = build_complex_svg();

    // 1. resvg + tiny-skia: parse SVG + rasterize 1024x1024 anti-aliased RGBA pixmap
    let t0 = Instant::now();
    let opt = usvg::Options::default();
    let tree = usvg::Tree::from_str(black_box(&svg_src), &opt).expect("parse svg");
    let mut pixmap = tiny_skia::Pixmap::new(1024, 1024).unwrap();
    resvg::render(&tree, tiny_skia::Transform::default(), &mut pixmap.as_mut());
    let ms_svg = t0.elapsed().as_secs_f64() * 1000.0;
    let h_svg = fnv1a(pixmap.data());

    // Build ImageBuffer from rendered RGBA pixels
    let img: ImageBuffer<Rgba<u8>, Vec<u8>> =
        ImageBuffer::from_raw(1024, 1024, pixmap.data().to_vec()).unwrap();

    // 2. image PNG encode + decode round-trip (1024x1024 RGBA)
    let t1 = Instant::now();
    let mut png_bytes = Vec::with_capacity(1024 * 1024);
    img.write_to(&mut Cursor::new(&mut png_bytes), ImageFormat::Png)
        .expect("png encode");
    let dec_png = image::load_from_memory_with_format(black_box(&png_bytes), ImageFormat::Png)
        .expect("png decode")
        .to_rgba8();
    let ms_png = t1.elapsed().as_secs_f64() * 1000.0;
    let h_png = fnv1a(dec_png.as_raw());

    // 3. image JPEG encode + decode + Lanczos3 resize (1024x1024 -> 512x512)
    let rgb = image::DynamicImage::ImageRgba8(img).to_rgb8();
    let t2 = Instant::now();
    let mut jpg_bytes = Vec::with_capacity(512 * 1024);
    rgb.write_to(&mut Cursor::new(&mut jpg_bytes), ImageFormat::Jpeg)
        .expect("jpeg encode");
    let dec_jpg = image::load_from_memory_with_format(black_box(&jpg_bytes), ImageFormat::Jpeg)
        .expect("jpeg decode");
    let resized = dec_jpg.resize_exact(512, 512, image::imageops::FilterType::Lanczos3);
    let ms_jpg = t2.elapsed().as_secs_f64() * 1000.0;
    let h_jpg = fnv1a(resized.to_rgb8().as_raw());

    println!(
        "GRAPHICS_OK svg={:#x}:{:.2}ms png={:#x}:{:.2}ms jpg_resize={:#x}:{:.2}ms",
        h_svg, ms_svg, h_png, ms_png, h_jpg, ms_jpg
    );
}
