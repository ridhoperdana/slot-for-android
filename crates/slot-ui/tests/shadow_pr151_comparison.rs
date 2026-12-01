//! Experimental OFF/ON proof of concept, using the production UI and GL renderer.
//! Uses the shared V6.5 shadow generator; historical OFF/V4/V5 references remain.
#![cfg(target_os = "linux")]
use std::{collections::HashMap, path::{Path, PathBuf}, fs};
use slot_gfx::{Compositor, Draw, TestEgl, TexId, OUT_H, out_w};
use slot_store::{Cart, Outline, Platform, ShellChoice, ShellFinish};
use slot_ui::cartridge_shadow::{cast_shadow, v65_style as preview_style, V5, SIDE_FADE_ABOVE, SIDE_FADE_BELOW};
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
    slot_ui::cartridge_shadow::cast_mask(body)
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
fn export_native_pr151_comparison() {
    let Ok(dir) = std::env::var("SHADOW_PR151_DIR") else { return; };
    let dir = PathBuf::from(dir);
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
        // One identical production carousel layout for all five captures.
        let mut faces = Vec::new();
        let mut shadows = Vec::new();
        for cart in &shelf.carts {
            let face = slot_ui::cart_face_with_material(cart,None);
            let tex = upload(&mut gpu,&face);
            let body = slot_ui::body_of(cart);
            let mask = preview_cast_mask(body);
            let scale = rack_scale * slot_ui::shelf_box_for(cart).0 / mask.texels().0 as f32;
            let cast = cast_shadow(&mut gpu,&mask,scale,preview_style(body,slot_ui::is_clear(cart)),Some(&face));
            let soft = pr151::soft_shadow(body);
            let drop_tex = gpu.create_texture(soft.w,soft.h,&soft.rgba);
            let drop = pr151::DropShadow::new(drop_tex,&soft);
            shadows.push((tex,cast,drop));
            faces.push(tex);
        }
        shelf.set_faces(faces);
        let back=asset(&root,&mut gpu,scene.bars[0]);
        let front=asset(&root,&mut gpu,scene.bars[1]);
        let mut row=Vec::new();
        shelf.draw_row(None,0.0,0.0,1.0,&mut row);
        let mut captures=Vec::new();
        for (version,strength) in [("off",0.0f32),("v65",0.0),("pr151-soft",0.5),("pr151-medium",0.75),("pr151-strong",1.0)] {
            let mut list=Vec::new();
            slot_ui::draw_ground_tinted(Some(wall),0.0,&mut list);
            // PR #151 puts every shadow underneath the entire row.
            if strength > 0.0 {
                for draw in &row {
                    if let Draw::Tex{x,y,w,h,tex,alpha}=*draw {
                        if let Some((_,_,shadow))=shadows.iter().find(|p|p.0==tex) {
                            list.push(shadow.draw(x,y,w,h,0.025,alpha*strength));
                        }
                    }
                }
            }
            // V6.5 emits the cast directly before its own cartridge.
            for draw in &row {
                if version == "v65" {
                    if let Draw::Tex{x,y,w,h,tex,alpha}=*draw {
                        if let Some((_,shadow,_))=shadows.iter().find(|p|p.0==tex) {
                            list.push(shadow.draw(x,y,w,h,alpha));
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
        for (name, indices) in [("off-v65-pr151-soft", [0usize,1,2]), ("v65-pr151-medium-strong",[1usize,3,4])] {
            let mut combined=Vec::with_capacity((w*h*12) as usize);
            for y in 0..h as usize {
                let start=y*w as usize*4;
                let end=start+w as usize*4;
                for i in indices { combined.extend_from_slice(&captures[i][start..end]); }
            }
            png(&dir.join(format!("{}-{}.png",scene.name,name)),w*3,h,&combined);
        }
        println!("{}: OFF / V6.5 / PR151 SOFT / MEDIUM / STRONG (native compositor)",scene.name);
    }
}

// Original algorithm from dontsnm's PR #151, with a test-only mask adapter.
mod pr151 {
//! Interface > Cart Shadow: a soft shadow that follows a cart's outline.
//!
//! The shadow is made from the outline every body already defines (`spec`),
//! so a new cart shape gets its shadow with no extra work. It is kept small
//! on purpose: the outline is averaged down to `SHADOW_W` texels across and
//! blurred, and the GPU's linear filter smooths it back up when it is drawn
//! at the cart's size, so one body costs about 14 KB and one quad per cart.
use slot_ui::{Body, Face};
// Adapter to the existing public mask APIs; identical mask coverage at 1x.
fn body_outline(body: Body) -> (Vec<u8>, u32, u32) {
 let mask = match body { Body::Gba => slot_ui::cart_shadow(), Body::Gb(s) => slot_ui::gb_cart_shadow(s), Body::Home(m) => slot_ui::home_cart_shadow(m) };
 let (w,h) = mask.texels();
 (mask.rgba.chunks_exact(4).map(|p|p[3]).collect(),w,h)
}

use slot_gfx::{Draw, TexId};

/// Texels across the cart, whatever its size or the screen's density.
const SHADOW_W: u32 = 64;
/// Box-blur radii in texels, applied in turn: 3 texels of reach.
const BLUR: [usize; 2] = [2, 1];
/// Texels of margin on every side: the blur's reach and two more, so the
/// texture's outer rows are exactly transparent and the shadow ends in the
/// background with no visible edge.
const SHADOW_PAD: usize = 3 + 2;

/// A body's shadow, ready to upload: black, with the blurred outline as alpha.
pub struct SoftShadow {
    pub rgba: Vec<u8>,
    pub w: u32,
    pub h: u32,
    /// The margin around the cart as a share of the cart's width / height.
    pub pad_x: f32,
    pub pad_y: f32,
}

impl Face for SoftShadow {
    fn rgba(&self) -> &[u8] {
        &self.rgba
    }
    fn texels(&self) -> (u32, u32) {
        (self.w, self.h)
    }
}

/// A body's shadow once uploaded: what `Shelf` needs to draw it.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct DropShadow {
    pub tex: TexId,
    pub pad_x: f32,
    pub pad_y: f32,
}

impl DropShadow {
    pub fn new(tex: TexId, shadow: &SoftShadow) -> DropShadow {
        DropShadow { tex, pad_x: shadow.pad_x, pad_y: shadow.pad_y }
    }

    /// The shadow of a cart (or lid) at (x, y, w, h): wider than it by the
    /// blur's margin and `drop` (a share of its height) lower.
    pub fn draw(&self, x: f32, y: f32, w: f32, h: f32, drop: f32, alpha: f32) -> Draw {
        let (x, y, w, h) = self.rect(x, y, w, h, drop);
        Draw::Tex { x, y, w, h, tex: self.tex, alpha }
    }

    /// As `draw`, turned by `turn` radians about its own centre: for the
    /// shadow of something that turns, like the core picker's lid.
    pub fn draw_turned(&self, x: f32, y: f32, w: f32, h: f32, drop: f32, alpha: f32, turn: f32) -> Draw {
        let (x, y, w, h) = self.rect(x, y, w, h, drop);
        Draw::Turned { x, y, w, h, tex: self.tex, alpha, turn }
    }

    fn rect(&self, x: f32, y: f32, w: f32, h: f32, drop: f32) -> (f32, f32, f32, f32) {
        (
            x - w * self.pad_x,
            y - h * self.pad_y + h * drop,
            w * (1.0 + 2.0 * self.pad_x),
            h * (1.0 + 2.0 * self.pad_y),
        )
    }
}

/// The soft shadow of `body`'s outline.
pub fn soft_shadow(body: Body) -> SoftShadow {
    let (mask, tw, th) = body_outline(body);
    soft_shadow_of(&mask, tw, th)
}

/// The soft shadow of an outline: `mask` is `tw` x `th` coverage, 0..=255.
pub fn soft_shadow_of(mask: &[u8], tw: u32, th: u32) -> SoftShadow {
    let (tw, th) = (tw.max(1) as usize, th.max(1) as usize);
    assert_eq!(mask.len(), tw * th, "an outline is one coverage byte per texel");
    let cw = tw.min(SHADOW_W as usize);
    let ch = ((th * cw + tw / 2) / tw).max(1);
    let (w, h) = (cw + 2 * SHADOW_PAD, ch + 2 * SHADOW_PAD);

    // Average the outline down into the middle of a zeroed grid.
    let mut grid = vec![0.0f32; w * h];
    for oy in 0..ch {
        let (y0, y1) = (oy * th / ch, ((oy + 1) * th / ch).max(oy * th / ch + 1));
        for ox in 0..cw {
            let (x0, x1) = (ox * tw / cw, ((ox + 1) * tw / cw).max(ox * tw / cw + 1));
            let mut sum = 0u32;
            for y in y0..y1 {
                sum += mask[y * tw + x0..y * tw + x1].iter().map(|&c| c as u32).sum::<u32>();
            }
            let n = ((y1 - y0) * (x1 - x0)) as f32;
            grid[(oy + SHADOW_PAD) * w + ox + SHADOW_PAD] = sum as f32 / (255.0 * n);
        }
    }

    let mut line = vec![0.0f32; w.max(h) + 1];
    for r in BLUR {
        for y in 0..h {
            box_blur(&mut grid[y * w..(y + 1) * w], r, &mut line);
        }
        let mut column = vec![0.0f32; h];
        for x in 0..w {
            for y in 0..h {
                column[y] = grid[y * w + x];
            }
            box_blur(&mut column, r, &mut line);
            for y in 0..h {
                grid[y * w + x] = column[y];
            }
        }
    }

    let mut rgba = Vec::with_capacity(w * h * 4);
    for v in grid {
        rgba.extend_from_slice(&[0, 0, 0, (v.clamp(0.0, 1.0) * 255.0).round() as u8]);
    }
    SoftShadow {
        rgba,
        w: w as u32,
        h: h as u32,
        pad_x: SHADOW_PAD as f32 / cw as f32,
        pad_y: SHADOW_PAD as f32 / ch as f32,
    }
}

/// Average each value with its `r` neighbours either side (zero beyond the
/// ends), in place; `sums` is scratch at least one longer than `values`.
fn box_blur(values: &mut [f32], r: usize, sums: &mut [f32]) {
    let n = values.len();
    sums[0] = 0.0;
    for i in 0..n {
        sums[i + 1] = sums[i] + values[i];
    }
    let width = (2 * r + 1) as f32;
    for i in 0..n {
        let (lo, hi) = (i.saturating_sub(r), (i + r + 1).min(n));
        values[i] = (sums[hi] - sums[lo]) / width;
    }
}


}
