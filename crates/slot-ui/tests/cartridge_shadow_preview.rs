//! Experimental OFF/ON proof of concept, using the production UI and GL renderer.
//! No changes to the application, its settings or its existing shadow masks.
#![cfg(target_os = "linux")]
use std::{collections::HashMap, path::{Path, PathBuf}, fs};
use slot_gfx::{Compositor, Draw, TestEgl, TexId, OUT_H, out_w};
use slot_store::{Cart, Outline, Platform, ShellChoice, ShellFinish};
use slot_ui::{Body, CartFace, Face, Shelf, MosaicTheme, MosaicLook, HomeMould, GbShell};

fn preview_png(w: u32, h: u32, rgba: &[u8]) -> Vec<u8> {
    assert_eq!(rgba.len(), (w*h*4) as usize);
    // read_frame's RGB is already composited against the wallpaper. Sprite
    // blending leaves a non-opaque framebuffer alpha; exporting it applies
    // transparency a second time in image viewers, producing white fringes
    // and pale shadows on dark themes. A full-screen preview must be opaque.
    // Discard that alpha, without changing RGB or the actual sprite textures.
    let rgb: Vec<u8> = rgba.chunks_exact(4).flat_map(|p| p[..3].iter().copied()).collect();
    let mut encoded = Vec::new();
    {
        let mut e = png::Encoder::new(&mut encoded, w, h);
        e.set_color(png::ColorType::Rgb);
        e.set_depth(png::BitDepth::Eight);
        e.write_header().unwrap().write_image_data(&rgb).unwrap();
    }
    encoded
}

fn png(path: &Path, w: u32, h: u32, rgba: &[u8]) {
    fs::write(path, preview_png(w, h, rgba)).unwrap();
}

#[test]
fn screenshot_export_preserves_composited_rgb_without_transparency() {
    // Black shadow, dark edge, light shell: residual framebuffer alpha must
    // not make any of these pixels depend on a viewer's white/black backing.
    let encoded = preview_png(3, 1, &[0, 0, 0, 191, 16, 17, 19, 164, 220, 210, 200, 172]);
    let mut reader = png::Decoder::new(std::io::Cursor::new(encoded)).read_info().unwrap();
    let mut decoded = vec![0; reader.output_buffer_size()];
    let info = reader.next_frame(&mut decoded).unwrap();
    assert_eq!(info.color_type, png::ColorType::Rgb);
    assert_eq!(&decoded[..info.buffer_size()], &[0, 0, 0, 16, 17, 19, 220, 210, 200]);
}

fn assert_only_darkens(off: &[u8], on: &[u8], context: &str) {
    assert_eq!(off.len(), on.len());
    for (i, (a, b)) in off.chunks_exact(4).zip(on.chunks_exact(4)).enumerate() {
        for c in 0..3 {
            assert!(b[c] <= a[c], "{context}: shadow lightens pixel {i}, channel {c}: {} -> {}", a[c], b[c]);
        }
    }
}

fn upload(gpu: &mut Compositor, face: &CartFace) -> TexId {
    let (w,h) = face.texels();
    gpu.create_texture(w,h,&face.rgba)
}

fn gb_fixture(shell: GbShell, finish: ShellFinish) -> Cart {
    Cart {
        platform: if shell == GbShell::Notched { Platform::Gb } else { Platform::Gbc },
        stem: "gb-outline".into(), title: "GB".into(), code: String::new(),
        rom: format!("{}gb-outline", slot_ui::TEST_CART_SCHEME).into(), label: None, battery: false,
        shell: Some(ShellChoice {
            outline: if shell == GbShell::Notched { Outline::Notched } else { Outline::Rounded },
            colour: [91, 162, 191], finish,
        }),
    }
}

fn preview_cast_mask(body: Body) -> CartFace {
    match body {
        Body::Gba => slot_ui::cart_shadow(),
        Body::Gb(shell) => {
            // Both GB and GBC use their real opaque bitmap's coverage,
            // including the curved corners, rather than an approximate SVG.
            // Keep the application assets and the V4/V5 references unchanged.
            let mut mask = slot_ui::cart_face_with(&gb_fixture(shell, ShellFinish::Solid), None);
            for p in mask.rgba.chunks_exact_mut(4) { p[..3].fill(0); }
            mask
        }
        Body::Home(mould) => slot_ui::home_cart_shadow(mould),
    }
}

// V4: retain V3 exactly for flat-base carts; soften the rounded GB/GBC/PICO-8 bases.
const SW: u32=256;
const SH: u32=64;
fn smooth(t:f32)->f32 { let t=t.clamp(0.0,1.0); t*t*(3.0-2.0*t) }
fn contact_shadow(rounded: bool)->Vec<u8> {
    let mut rgba=vec![0u8;(SW*SH*4) as usize];
    for y in 0..SH {
        let v=y as f32/(SH-1) as f32;
        // Soft Gaussian-like falloff, with a fully transparent last row.
        let tail=(-5.0f32).exp();
        let vertical=(((-5.0*v*v).exp()-tail)/(1.0-tail)).clamp(0.0,1.0);
        for x in 0..SW {
            let u=x as f32/(SW-1) as f32;
            let edge=u.min(1.0-u);
            // Broad, almost flat across the base: soften only the very ends.
            let horizontal=if rounded {
                // Fade the last few percent of the base more gently, without
                // dark tips under the rounded corners of GB/GBC/PICO-8.
                smooth(edge/(0.058+0.025*v))
            } else { smooth(edge/(0.024+0.014*v)) };
            let opacity=if rounded {0.30} else {0.34};
            rgba[((y*SW+x)*4+3) as usize]=(255.0*opacity*horizontal*vertical).round() as u8;
        }
    }
    rgba
}
// Read the actual bottom bounds; the existing silhouette is never drawn.
fn base_bounds(mask:&CartFace,rounded:bool)->(f32,f32,f32) {
    let (mw,mh)=mask.texels();
    let mut bottom=0;
    for y in 0..mh {
        if (0..mw).any(|x|mask.rgba[((y*mw+x)*4+3) as usize]>127) {bottom=y+1;}
    }
    assert!(bottom>0);
    let mut left=mw; let mut right=0;
    // Round-corner shells use the lowest 2% rather than the widest
    // part of the last 6.25%; this avoids extending into their cut corners.
    let band=if rounded {(mh/50).max(1)} else {(mh/16).max(1)};
    for y in bottom.saturating_sub(band)..bottom {
        for x in 0..mw {
            if mask.rgba[((y*mw+x)*4+3) as usize]>127 {left=left.min(x);right=right.max(x+1);}
        }
    }
    assert!(right>left);
    (left as f32/mw as f32,right as f32/mw as f32,bottom as f32/mh as f32)
}

// V5: the paired screenshots in #142 suggest ~63% opacity, a 15 px downward
// offset and an 8 px Gaussian sigma on the 720 px panel. Convert that to the
// 480-high logical canvas. These are visual estimates, not the mockup's source
// settings. Keep V4 and V5 unchanged as visual references.
const CAST_OFFSET: f32 = 10.3;
const CAST_SIGMA: f32 = 5.4;
// GB/GBC: keep the side background unchanged until the lower corner region.
// Fade into the existing shadow over 24 logical pixels, instead of clipping
// its quad at the base (V6.3) or darkening the entire side edge (V6.4).
const SIDE_FADE_ABOVE: f32 = 20.0;
const SIDE_FADE_BELOW: f32 = 4.0;

#[derive(Clone, Copy)]
enum EdgeMode { Legacy, Opaque, Clear }

#[derive(Clone, Copy)]
struct CastStyle {
    opacity: f32,
    side_sigma: f32,
    solid_knockout: bool,
    edge: EdgeMode,
}

const V5: CastStyle = CastStyle { opacity: 0.63, side_sigma: CAST_SIGMA, solid_knockout: false, edge: EdgeMode::Legacy };
// V6: 15% less opacity overall, with a narrower horizontal falloff to quiet
// the side halo. Preserve the silhouette, downward offset and vertical blur.
const V6: CastStyle = CastStyle { opacity: 0.63 * 0.85, side_sigma: 4.2, solid_knockout: true, edge: EdgeMode::Legacy };

fn preview_style(body: Body, clear: bool) -> CastStyle {
    // V6.5 keeps V6.4 contour blending and smoothly suppresses the upper side
    // halo on GB/GBC. Other moulds retain their approved render.
    let edge = if !matches!(body, Body::Gb(_)) { EdgeMode::Legacy }
        else if clear { EdgeMode::Clear } else { EdgeMode::Opaque };
    CastStyle { edge, ..V6 }
}

#[derive(Clone, Copy)]
struct CastShadow {
    tex: TexId,
    pad_x: f32,
    pad_y: f32,
    width: f32,
    height: f32,
}

impl CastShadow {
    fn draw(self, x: f32, y: f32, w: f32, h: f32, alpha: f32) -> Draw {
        Draw::Tex {
            x: x - w * self.pad_x,
            y: y - h * self.pad_y,
            w: w * self.width,
            h: h * self.height,
            tex: self.tex,
            alpha,
        }
    }
}

// This work happens once per mould/material, before drawing any frame. The GPU only
// draws one extra cached texture per visible cartridge, including neighbours.
fn cast_shadow(gpu: &mut Compositor, mask: &CartFace, scale: f32, style: CastStyle, face: Option<&CartFace>) -> CastShadow {
    let (mw, mh) = mask.texels();
    if matches!(style.edge, EdgeMode::Clear) {
        assert_eq!(face.expect("clear shadow needs the rendered face alpha").texels(), (mw, mh));
    }
    let sigma = CAST_SIGMA / scale;
    let side_sigma = style.side_sigma / scale;
    let offset = CAST_OFFSET / scale;
    let radius = (3.0 * sigma).ceil() as i32;
    let pad = radius as usize + offset.ceil() as usize + 1;
    let (w, h) = (mw as usize + 2 * pad, mh as usize + 2 * pad);
    let mut shape = vec![0.0f32; w * h];
    for y in 0..mh as usize {
        for x in 0..mw as usize {
            shape[(y + pad) * w + x + pad] =
                mask.rgba[(y * mw as usize + x) * 4 + 3] as f32 / 255.0;
        }
    }
    let kernel = |sigma: f32| {
        let mut taps: Vec<f32> = (-radius..=radius)
            .map(|i| (-0.5 * (i as f32 / sigma).powi(2)).exp()).collect();
        let sum: f32 = taps.iter().sum();
        for weight in &mut taps { *weight /= sum; }
        taps
    };
    let horizontal = kernel(side_sigma);
    let vertical = kernel(sigma);
    let mut across = vec![0.0f32; w * h];
    let mut blurred = vec![0.0f32; w * h];
    for y in 0..h {
        for x in 0..w {
            for (tap, &weight) in horizontal.iter().enumerate() {
                let sx = x as i32 + tap as i32 - radius;
                if (0..w as i32).contains(&sx) {
                    across[y * w + x] += shape[y * w + sx as usize] * weight;
                }
            }
        }
    }
    for y in 0..h {
        for x in 0..w {
            for (tap, &weight) in vertical.iter().enumerate() {
                let sy = y as i32 + tap as i32 - radius;
                if (0..h as i32).contains(&sy) {
                    blurred[y * w + x] += across[sy as usize * w + x] * weight;
                }
            }
        }
    }
    let mut rgba = vec![0u8; w * h * 4];
    let bottom = (0..mh as usize).rfind(|&y| {
        (0..mw as usize).any(|x| mask.rgba[(y * mw as usize + x) * 4 + 3] > 127)
    }).expect("shadow mask must have a body") + 1;
    for y in 0..h {
        let sy = y as f32 - offset;
        let y0 = sy.floor() as i32;
        let f = sy - y0 as f32;
        // A continuous zero-slope fade retains the soft lower shadow without
        // the side contrast that made the bitmap's light rim stand out. The
        // padded quad stays intact, including its rounded lower-corner falloff.
        let side_fade = if matches!(style.edge, EdgeMode::Legacy) { 1.0 } else {
            let from_base = (y as f32 + 0.5 - (pad + bottom) as f32) * scale;
            smooth((from_base + SIDE_FADE_ABOVE) / (SIDE_FADE_ABOVE + SIDE_FADE_BELOW))
        };
        for x in 0..w {
            let sample = |row: i32| {
                if (0..h as i32).contains(&row) { blurred[row as usize * w + x] }
                else { 0.0 }
            };
            let shifted = sample(y0) * (1.0 - f) + sample(y0 + 1) * f;
            // Knock out the unshifted silhouette: clear Cart Studio plastics
            // and their labels must not be darkened by their own cast shadow.
            // Some imported masks (Neo Geo) have 252-254 alpha throughout
            // their solid interior. Treat near-opaque coverage as solid for
            // the knockout, so it cannot leak a faint shadow through a shell.
            // Keep the V5 reference's original calculation unchanged.
            let cover = shape[y * w + x];
            let outside = match style.edge {
                EdgeMode::Legacy => {
                    if style.solid_knockout && cover >= 250.0 / 255.0 { 0.0 }
                    else { 1.0 - cover }
                }
                // Opaque plastic already hides the shadow. Knocking it out
                // again applies its antialiasing twice, leaving a light rim.
                EdgeMode::Opaque => 1.0,
                EdgeMode::Clear => {
                    // The face quad stops at its texture bounds; the padded
                    // shadow quad does not. Leave a one-texel guard at those
                    // bounds so linear filtering cannot carry the knockout
                    // beyond the face and create a bright line below its base.
                    let at_quad_edge = x <= pad || x >= pad + mw as usize - 1
                        || y <= pad || y >= pad + mh as usize - 1;
                    let a = if (pad..pad + mw as usize).contains(&x)
                        && (pad..pad + mh as usize).contains(&y) {
                        face.unwrap().rgba[((y - pad) * mw as usize + x - pad) * 4 + 3] as f32 / 255.0
                    } else { 0.0 };
                    // The final face blend contributes another (1-a). Account
                    // for it once, while keeping the clear shell's interior
                    // free of its own shadow. Labels stay protected as well.
                    let coverage = cover.max(a);
                    if at_quad_edge { 1.0 }
                    else if coverage >= 250.0 / 255.0 { 0.0 }
                    else { ((1.0 - coverage) / (1.0 - a)).clamp(0.0, 1.0) }
                }
            };
            rgba[(y * w + x) * 4 + 3] =
                (255.0 * style.opacity * shifted * outside * side_fade).round() as u8;
        }
    }
    // Leave a transparent perimeter so GL's clamped texture edge cannot streak.
    assert!((0..w).all(|x| rgba[x * 4 + 3] == 0 && rgba[((h - 1) * w + x) * 4 + 3] == 0));
    assert!((0..h).all(|y| rgba[(y * w) * 4 + 3] == 0 && rgba[(y * w + w - 1) * 4 + 3] == 0));
    CastShadow {
        tex: gpu.create_texture(w as u32, h as u32, &rgba),
        pad_x: pad as f32 / mw as f32,
        pad_y: pad as f32 / mh as f32,
        width: w as f32 / mw as f32,
        height: h as f32 / mh as f32,
    }
}

fn asset(root: &Path, gpu: &mut Compositor, path: &str) -> TexId {
    let bytes = fs::read(root.join(path)).unwrap();
    let (rgba,w,h) = slot_ui::decode_png(&bytes).unwrap();
    gpu.create_texture(w,h,&rgba)
}

struct Scene {
    name: &'static str, platform: Platform, shelf: usize, theme: MosaicTheme,
    names: [&'static str;5], bars: [&'static str;2],
}

#[test]
fn export_cartridge_shadow_comparison() {
    let dir = PathBuf::from(std::env::var("SHADOW_PREVIEW_DIR").expect("SHADOW_PREVIEW_DIR"));
    fs::create_dir_all(&dir).unwrap();
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let scenes = [
        Scene {name:"snes-original",platform:Platform::Snes,shelf:4,theme:MosaicTheme::Original,
            names:["Super Mario Kart (USA)","Super Mario World (USA)","Ninja Gaiden Trilogy (USA)","Super Metroid (USA)","F-Zero (USA)"],
            bars:["assets/home/slot_back_snes.png","assets/home/slot_front_snes.png"]},
        Scene {name:"pico8-original",platform:Platform::Pico8,shelf:12,theme:MosaicTheme::Original,
            names:["Celeste","Alpaca","Breakout Hero","Splore","Pico Racer"],
            bars:["assets/home/slot_back_p8.png","assets/home/slot_front_p8.png"]},
        Scene {name:"gba-dark",platform:Platform::Gba,shelf:0,theme:MosaicTheme::Dark,
            names:["Golden Sun (USA)","Metroid Fusion (USA)","Pokemon Emerald (USA)","Wario Land 4 (USA)","Mario Kart (USA)"],
            bars:["assets/slot_back_gba_dark.png","assets/slot_front_gba_dark.png"]},
        Scene {name:"gb-original",platform:Platform::Gb,shelf:1,theme:MosaicTheme::Original,
            names:["Super Mario Land (World)","Tetris (World)","Kirby's Dream Land (USA, Europe)","Donkey Kong (World)","Wario Land (World)"],
            bars:["assets/slot_back_gb.png","assets/slot_front_gb.png"]},
        Scene {name:"gbc-light",platform:Platform::Gbc,shelf:2,theme:MosaicTheme::Light,
            names:["Wario Land 3 (USA)","Pokemon Gold (USA)","Pokemon Crystal (USA)","Pokemon Silver (USA)","Shantae (USA)"],
            bars:["assets/slot_back_gbc_light.png","assets/slot_front_gbc_light.png"]},
        // Keep the old GBC fixture unchanged for V4 parity. Its absent ROM
        // header chooses a notched GB shell; explicitly exercise a clear,
        // rounded GBC shell in this additional scene.
        Scene {name:"gbc-clear-light",platform:Platform::Gbc,shelf:2,theme:MosaicTheme::Light,
            names:["Wario Land 3 (USA)","Pokemon Gold (USA)","Pokemon Crystal (USA)","Pokemon Silver (USA)","Shantae (USA)"],
            bars:["assets/slot_back_gbc_light.png","assets/slot_front_gbc_light.png"]},
        Scene {name:"neogeo-dark",platform:Platform::NeoGeo,shelf:13,theme:MosaicTheme::Dark,
            names:["Samurai Shodown","Metal Slug","Metal Slug 2","Metal Slug X","King of Fighters 98"],
            bars:["assets/home/slot_back_neogeo_dark.png","assets/home/slot_front_neogeo_dark.png"]},
        Scene {name:"snes-oled",platform:Platform::Snes,shelf:4,theme:MosaicTheme::Oled,
            names:["Super Mario Kart (USA)","Super Mario World (USA)","Ninja Gaiden Trilogy (USA)","Super Metroid (USA)","F-Zero (USA)"],
            bars:["assets/home/slot_back_snes_dark.png","assets/home/slot_front_snes_dark.png"]},
        Scene {name:"pico8-oled",platform:Platform::Pico8,shelf:12,theme:MosaicTheme::Oled,
            names:["Celeste","Alpaca","Breakout Hero","Splore","Pico Racer"],
            bars:["assets/home/slot_back_p8_dark.png","assets/home/slot_front_p8_dark.png"]},
    ];
    let surface = TestEgl::new();
    slot_ui::density::set_scale(1.0);
    slot_gfx::set_canvas_for_panel((720,720));
    let focus_gb = std::env::var("SHADOW_PREVIEW_FOCUS").is_ok_and(|value| value == "gb");
    for scene in scenes.into_iter().filter(|s| !focus_gb || matches!(s.platform, Platform::Gb | Platform::Gbc)) {
        // Square logical canvas like the RG Rotate in the issue.
        slot_gfx::set_canvas_for_panel((720,720));
        let mut gpu = Compositor::new(&surface).unwrap();
        let (w,h) = (out_w(),OUT_H);
        let wallpaper = slot_ui::mosaic::mosaic(scene.shelf,scene.theme,
            MosaicLook{halo:0,blur:30},w,h).unwrap();
        let wall = gpu.create_texture(w,h,&wallpaper);
        let mut shelf = Shelf::new(scene.names.iter().map(|name| {
            let label = if *name=="Splore" {Some(root.join("assets/pico8/splore-label.png"))} else {None};
            let shell = if scene.name == "gbc-clear-light" {
                Some(ShellChoice { outline: Outline::Rounded, colour: [91, 162, 191], finish: ShellFinish::Clear })
            } else { slot_ui::home_shell(scene.platform,name,"","") };
            Cart {platform:scene.platform,stem:name.to_string(),title:name.to_string(),
                code:String::new(),rom:PathBuf::from(format!("{name}.rom")),label,
                shell,battery:false}
        }).collect());
        shelf.select(2);
        shelf.scroll=shelf.scroll_target();
        let rack_scale = shelf.selected_rect().unwrap().2
            / slot_ui::shelf_box_for(&shelf.carts[shelf.index]).0;
        let mut faces = Vec::new();
        let mut shadows = Vec::new();
        let mut cast_cache = HashMap::new();
        let rounded=matches!(scene.platform,Platform::Gb|Platform::Gbc|Platform::Pico8);
        let shadow_tex = gpu.create_texture(SW,SH,&contact_shadow(rounded));
        for cart in &shelf.carts {
            let face = slot_ui::cart_face_with_material(cart,None);
            let tex = upload(&mut gpu,&face);
            let body = slot_ui::body_of(cart);
            let mask = match body {
                Body::Gba => slot_ui::cart_shadow(),
                Body::Gb(shell) => slot_ui::gb_cart_shadow(shell),
                Body::Home(mould) => slot_ui::home_cart_shadow(mould),
            };
            let (left,right,bottom) = base_bounds(&mask,rounded);
            let material = slot_ui::shell_for(cart).finish as u8;
            let cast = *cast_cache.entry((body, material)).or_insert_with(|| {
                let scale = rack_scale * slot_ui::shelf_box_for(cart).0 / mask.texels().0 as f32;
                // Both are cached only to compare the two preview versions.
                [cast_shadow(&mut gpu, &mask, scale, V5, None),
                 cast_shadow(&mut gpu, &preview_cast_mask(body), scale,
                     preview_style(body, slot_ui::is_clear(cart)), Some(&face))]
            });
            shadows.push((tex,left,right,bottom,cast));
            faces.push(tex);
        }
        shelf.set_faces(faces);
        let back=asset(&root,&mut gpu,scene.bars[0]);
        let front=asset(&root,&mut gpu,scene.bars[1]);
        let mut row=Vec::new();
        shelf.draw_row(None,0.0,0.0,1.0,&mut row);
        let mut captures=Vec::new();
        for version in ["off", "v4", "v5", "on"] {
            let mut list=Vec::new();
            slot_ui::draw_ground_tinted(Some(wall),0.0,&mut list);
            for draw in &row {
                if version != "off" {
                    if let Draw::Tex{x,y,w,h,tex,alpha}=*draw {
                        if let Some(&(_,left,right,bottom,cast))=shadows.iter().find(|p|p.0==tex) {
                            if version == "on" || version == "v5" {
                                let current = if version == "on" { cast[1] } else { cast[0] };
                                list.push(current.draw(x,y,w,h,alpha));
                            } else {
                            let base=w*(right-left);
                            let inset=base*if rounded {0.012} else {0.0025};
                            let shadow_w=base-2.0*inset;
                            // A longer, fainter tail avoids the hard narrow dark band of v2.
                            let shadow_h=(base*0.073).clamp(9.0,24.0);
                            let shadow_x=x+w*left+inset;
                            let shadow_y=y+h*bottom;
                            assert!(shadow_x>=x && shadow_x+shadow_w<=x+w+0.001);
                            list.push(Draw::Tex{x:shadow_x,y:shadow_y,
                                w:shadow_w,h:shadow_h,tex:shadow_tex,alpha});
                            }
                        }
                    }
                }
                list.push(draw.clone());
            }
            slot_ui::draw_empty_slot_with(Some((back,front)),&mut list);
            gpu.begin_frame();
            gpu.draw_list(&list);
            let pixels=gpu.read_frame();
            png(&dir.join(format!("{}-{}.png",scene.name,version)),w,h,&pixels);
            captures.push(pixels);
        }
        if scene.theme!=MosaicTheme::Oled { assert_ne!(captures[0],captures[3],"shadow must be visible"); }
        assert_only_darkens(&captures[0], &captures[3], scene.name);
        for (name, left) in [("comparison", 0), ("v5-v6", 2)] {
        let mut combined=Vec::with_capacity((w*h*8) as usize);
        for y in 0..h as usize {
            let start=y*w as usize*4;
            let end=start+w as usize*4;
            combined.extend_from_slice(&captures[left][start..end]);
            combined.extend_from_slice(&captures[3][start..end]);
        }
        png(&dir.join(format!("{}-{name}.png",scene.name)),w*2,h,&combined);
        }
        println!("{}: OFF / V4 / V5 / V6.5, production compositor, {} cached mould/material pair(s)",scene.name,cast_cache.len());
    }
    audit_gb_contours(&surface);
    if !focus_gb { audit_all_moulds(&surface, &dir); }
}

// Exercise every production shape, including regional/publisher variants.
// Keep this in the GL test above: the canvas and EGL context are thread-local
// or global and must not be driven by competing test threads.
fn audit_all_moulds(surface: &TestEgl, dir: &Path) {
    let audit_dir = dir.join("audit");
    fs::create_dir_all(&audit_dir).unwrap();
    let mut fixtures = vec![
        ("gba", Platform::Gba, Outline::Auto, Body::Gba),
        ("gb", Platform::Gb, Outline::Notched, Body::Gb(GbShell::Notched)),
        ("gbc", Platform::Gbc, Outline::Rounded, Body::Gb(GbShell::Rounded)),
    ];
    fixtures.extend(HomeMould::ALL.map(|m| (m.name(), m.platform(), m.outline(), Body::Home(m))));
    let mut report = String::from("V6.5 preview audit\n29 shapes, 15 systems, 4 themes, 2 shell finishes.\nEach comparison: shadow OFF left / V6.5 ON right.\nChecks: opaque RGB export; no pixel brightened by shadow; shell interiors unchanged.\nGB/GBC: upper sides identical to OFF, smooth transition into the lower shadow, no horizontal cut at the corners; selected/neighbour sizes, subpixel positions, 1x/1.333x densities.\n\n");
    let mut cases = 0;
    for (name, platform, outline, expected_body) in fixtures {
        let mut gpu = Compositor::new(surface).unwrap();
        let (w, h) = (out_w(), OUT_H);
        let shelf_index = Platform::ALL.iter().position(|&p| p == platform).unwrap();
        let mask = preview_cast_mask(expected_body);
        let mask_tex = upload(&mut gpu, &mask);
        let mut cast = None;
        for (finish_name, finish) in [("solid", ShellFinish::Solid), ("clear", ShellFinish::Clear)] {
            let colour = if finish == ShellFinish::Clear { [91, 162, 191] }
                else { slot_ui::home_shell(platform, "", "", "").map(|s| s.colour).unwrap_or([165, 168, 173]) };
            let mut shelf = Shelf::new((0..3).map(|i| Cart {
                platform, stem: format!("{name}-{i}"), title: name.to_string(), code: String::new(),
                rom: format!("{}{name}/{i}", slot_ui::TEST_CART_SCHEME).into(),
                label: None, shell: Some(ShellChoice { outline, colour, finish }), battery: false,
            }).collect());
            shelf.select(1);
            shelf.scroll = shelf.scroll_target();
            assert_eq!(slot_ui::body_of(&shelf.carts[1]), expected_body, "audit must use requested mould");
            let face = slot_ui::cart_face_with_material(&shelf.carts[1], None);
            let tex = upload(&mut gpu, &face);
            let scale = shelf.selected_rect().unwrap().2 / mask.texels().0 as f32;
            let style = preview_style(expected_body, slot_ui::is_clear(&shelf.carts[1]));
            let shadow = if matches!(expected_body, Body::Gb(_)) {
                cast_shadow(&mut gpu, &mask, scale, style, Some(&face))
            } else {
                *cast.get_or_insert_with(|| cast_shadow(&mut gpu, &mask, scale, style, None))
            };
            shelf.set_faces(vec![tex; 3]);
            let mut row = Vec::new();
            shelf.draw_row(None, 0.0, 0.0, 1.0, &mut row);

            // Render the actual silhouette with the same fractional geometry.
            // Check its full interior (including transparent plastics), leaving
            // a two-pixel antialiased contour out of the equality assertion.
            let mut coverage = vec![Draw::Rect { x: 0.0, y: 0.0, w: w as f32, h: h as f32, colour: [1.0; 4] }];
            for draw in &row {
                if let Draw::Tex { x, y, w, h, tex: t, alpha } = *draw {
                    if t == tex { coverage.push(Draw::Tex { x, y, w, h, tex: mask_tex, alpha }); }
                }
            }
            gpu.begin_frame();
            gpu.draw_list(&coverage);
            let coverage = gpu.read_frame();
            let mut interior = Vec::new();
            for y in 2..h as usize - 2 {
                for x in 2..w as usize - 2 {
                    if (y-2..=y+2).all(|cy| (x-2..=x+2).all(|cx| coverage[(cy*w as usize+cx)*4] <= 5)) {
                        interior.push((y*w as usize+x)*4);
                    }
                }
            }
            assert!(!interior.is_empty(), "{name}: no shell interior checked");
            for (theme_name, theme) in [("original", MosaicTheme::Original), ("light", MosaicTheme::Light),
                ("dark", MosaicTheme::Dark), ("oled", MosaicTheme::Oled)] {
                let wallpaper = slot_ui::mosaic::mosaic(shelf_index, theme, MosaicLook { halo: 0, blur: 30 }, w, h).unwrap();
                let wall = gpu.create_texture(w, h, &wallpaper);
                let context = format!("{name}-{finish_name}-{theme_name}");
                let mut frames = Vec::new();
                for enabled in [false, true] {
                    let mut list = Vec::new();
                    slot_ui::draw_ground_tinted(Some(wall), 0.0, &mut list);
                    for draw in &row {
                        if enabled {
                            if let Draw::Tex { x, y, w, h, tex: t, alpha } = *draw {
                                if t == tex { list.push(shadow.draw(x, y, w, h, alpha)); }
                            }
                        }
                        list.push(*draw);
                    }
                    gpu.begin_frame();
                    gpu.draw_list(&list);
                    frames.push(gpu.read_frame());
                }
                assert_only_darkens(&frames[0], &frames[1], &context);
                for &i in &interior {
                    assert_eq!(&frames[0][i..i+3], &frames[1][i..i+3], "{context}: shadow changes shell interior at {}", i/4);
                }
                let mut pair = Vec::with_capacity((w*h*8) as usize);
                for y in 0..h as usize {
                    let start = y*w as usize*4;
                    let end = start+w as usize*4;
                    pair.extend_from_slice(&frames[0][start..end]);
                    pair.extend_from_slice(&frames[1][start..end]);
                }
                png(&audit_dir.join(format!("{context}.png")), w*2, h, &pair);
                report.push_str(&format!("PASS {context}: no brightening, {} interior pixels unchanged\n", interior.len()));
                cases += 1;
            }
        }
        println!("audit {name}: solid + clear, Original / Light / Dark / OLED passed");
    }
    assert_eq!(cases, 29*2*4);
    fs::write(dir.join("audit.txt"), report).unwrap();
}

// Regress both V6.4's side-contrast rim and V6.3's horizontal cut. Compare the
// real composited sides against OFF, and inspect the filtered lower corners
// at the selected/neighbour sizes and fractional carousel positions.
fn audit_gb_contours(surface: &TestEgl) {
    let mut cases = 0;
    for density in [1.0, 4.0 / 3.0] {
        slot_ui::density::with_scale(density, || {
            let mut gpu = Compositor::new(surface).unwrap();
            let (cw, ch) = (out_w(), OUT_H);
            let ground = Draw::Rect { x: 0.0, y: 0.0, w: cw as f32, h: ch as f32, colour: [1.0; 4] };
            for shell in [GbShell::Notched, GbShell::Rounded] {
            let body = Body::Gb(shell);
            let mask = preview_cast_mask(body);
            let mask_tex = upload(&mut gpu, &mask);
            let mut faces = Vec::new();
            for finish in [ShellFinish::Solid, ShellFinish::Clear] {
                let cart = gb_fixture(shell, finish);
                let face = slot_ui::cart_face_with_material(&cart, None);
                faces.push((finish, upload(&mut gpu, &face), face));
            }
            for scale in [0.846, 0.846 * 0.78] {
                let (w, h) = (mask.w as f32 * scale, mask.h as f32 * scale);
                for (finish, tex, pixels) in &faces {
                let shadow = cast_shadow(&mut gpu, &mask, w / mask.texels().0 as f32,
                    preview_style(body, *finish == ShellFinish::Clear), Some(pixels));
                for fraction in [0.0, 0.375] {
                    let (x, y) = (100.0 + fraction, 60.0 + fraction);
                    let face = Draw::Tex { x, y, w, h, tex: *tex, alpha: 1.0 };
                    gpu.begin_frame();
                    gpu.draw_list(&[ground, Draw::Tex { x, y, w, h, tex: mask_tex, alpha: 1.0 }]);
                    let coverage = gpu.read_frame();
                    gpu.begin_frame();
                    gpu.draw_list(&[ground, shadow.draw(x, y, w, h, 1.0)]);
                    let shadow_frame = gpu.read_frame();
                    gpu.begin_frame();
                    gpu.draw_list(&[ground, face]);
                    let off = gpu.read_frame();
                    gpu.begin_frame();
                    gpu.draw_list(&[ground, shadow.draw(x, y, w, h, 1.0), face]);
                    let on = gpu.read_frame();
                    let context = format!("{shell:?} {finish:?}, density {density}, scale {scale}, fraction {fraction}");
                    assert_only_darkens(&off, &on, &context);

                    let at = |frame: &[u8], px: usize, py: usize| frame[(py * cw as usize + px) * 4];
                    let bounds = |py: usize| {
                        let inside = |px: &usize| at(&coverage, *px, py) < 128;
                        let left = (0..cw as usize).find(inside).unwrap();
                        let right = (0..cw as usize).rfind(inside).unwrap();
                        (left, right)
                    };
                    // Above the lower fade, the shell, its antialiased contour
                    // AND the adjacent background must match OFF exactly. A
                    // no-brightening check alone cannot catch a contrast rim.
                    let unchanged_until = (y + h - SIDE_FADE_ABOVE - 1.0).floor() as usize;
                    for py in 0..unchanged_until {
                        for px in 0..cw as usize {
                            let i = (py * cw as usize + px) * 4;
                            assert_eq!(&off[i..i+3], &on[i..i+3],
                                "{context}: changed upper side/background at {px},{py}");
                        }
                    }
                    // Outside the two lower corners, a continuous Gaussian
                    // changes gradually. The old bottom-only crop jumps in a
                    // single row and leaves two short horizontal dark tails.
                    let (left, right) = bounds((y + h * 0.85) as usize);
                    let mut corner_samples = 0;
                    let mut upper_shadow = 0;
                    for py in unchanged_until..(y + h + SIDE_FADE_BELOW + 7.0) as usize {
                        for px in (left - 6..left + 3).chain(right - 2..right + 7) {
                            if at(&coverage, px, py) >= 250 && at(&coverage, px, py + 1) >= 250 {
                                let a = at(&shadow_frame, px, py);
                                let b = at(&shadow_frame, px, py + 1);
                                if a.abs_diff(b) > 12 {
                                    let dir = PathBuf::from(std::env::var("SHADOW_PREVIEW_DIR").unwrap());
                                    for (name, pixels) in [("coverage", &coverage), ("shadow", &shadow_frame), ("off", &off), ("on", &on)] {
                                        png(&dir.join(format!("contour-failure-{name}.png")), cw, ch, pixels);
                                    }
                                }
                                assert!(a.abs_diff(b) <= 12,
                                    "{context}: abrupt lower-corner step at {px},{py}: {a} -> {b}");
                                corner_samples += 1;
                                if (py as f32) < y + h - 1.0 && a < 245 { upper_shadow += 1; }
                            }
                        }
                    }
                    assert!(corner_samples > 50 && upper_shadow > 0, "{context}: corner checks missed the shadow");
                    cases += 1;
                }
                }
            }
            }
        });
    }
    assert_eq!(cases, 32);
    println!("GB/GBC contours: {cases} cases passed; upper sides/background equal OFF, gradual lower-corner transition, solid/clear, selected/neighbour sizes, fractional positions, 1x and 1.333x densities");
}
