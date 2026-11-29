//! Experimental OFF/ON proof of concept, using the production UI and GL renderer.
//! No changes to the application, its settings or its existing shadow masks.
#![cfg(target_os = "linux")]
use std::{path::{Path, PathBuf}, fs};
use slot_gfx::{Compositor, Draw, TestEgl, TexId, OUT_H, out_w};
use slot_store::{Cart, Platform};
use slot_ui::{Body, CartFace, Face, Shelf, MosaicTheme, MosaicLook};

fn png(path: &Path, w: u32, h: u32, rgba: &[u8]) {
    assert_eq!(rgba.len(), (w*h*4) as usize);
    let mut e = png::Encoder::new(std::io::BufWriter::new(fs::File::create(path).unwrap()), w, h);
    e.set_color(png::ColorType::Rgba);
    e.set_depth(png::BitDepth::Eight);
    e.write_header().unwrap().write_image_data(rgba).unwrap();
}

fn upload(gpu: &mut Compositor, face: &CartFace) -> TexId {
    let (w,h) = face.texels();
    gpu.create_texture(w,h,&face.rgba)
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
    for scene in scenes {
        // Square logical canvas like the RG Rotate in the issue.
        slot_gfx::set_canvas_for_panel((720,720));
        let mut gpu = Compositor::new(&surface).unwrap();
        let (w,h) = (out_w(),OUT_H);
        let wallpaper = slot_ui::mosaic::mosaic(scene.shelf,scene.theme,
            MosaicLook{halo:0,blur:30},w,h).unwrap();
        let wall = gpu.create_texture(w,h,&wallpaper);
        let mut shelf = Shelf::new(scene.names.iter().map(|name| {
            let label = if *name=="Splore" {Some(root.join("assets/pico8/splore-label.png"))} else {None};
            Cart {platform:scene.platform,stem:name.to_string(),title:name.to_string(),
                code:String::new(),rom:PathBuf::from(format!("{name}.rom")),label,
                shell:slot_ui::home_shell(scene.platform,name,"",""),battery:false}
        }).collect());
        let mut faces = Vec::new();
        let mut shadows = Vec::new();
        let rounded=matches!(scene.platform,Platform::Gb|Platform::Gbc|Platform::Pico8);
        let shadow_tex = gpu.create_texture(SW,SH,&contact_shadow(rounded));
        for cart in &shelf.carts {
            let face = slot_ui::cart_face_with_material(cart,None);
            let tex = upload(&mut gpu,&face);
            let mask = match slot_ui::body_of(cart) {
                Body::Gba => slot_ui::cart_shadow(),
                Body::Gb(shell) => slot_ui::gb_cart_shadow(shell),
                Body::Home(mould) => slot_ui::home_cart_shadow(mould),
            };
            let (left,right,bottom) = base_bounds(&mask,rounded);
            shadows.push((tex,left,right,bottom));
            faces.push(tex);
        }
        shelf.set_faces(faces);
        shelf.select(2);
        shelf.scroll=shelf.scroll_target();
        let back=asset(&root,&mut gpu,scene.bars[0]);
        let front=asset(&root,&mut gpu,scene.bars[1]);
        let mut row=Vec::new();
        shelf.draw_row(None,0.0,0.0,1.0,&mut row);
        let mut captures=Vec::new();
        for on in [false,true] {
            let mut list=Vec::new();
            slot_ui::draw_ground_tinted(Some(wall),0.0,&mut list);
            for draw in &row {
                if on {
                    if let Draw::Tex{x,y,w,h,tex,alpha}=*draw {
                        if let Some(&(_,left,right,bottom))=shadows.iter().find(|p|p.0==tex) {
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
                list.push(draw.clone());
            }
            slot_ui::draw_empty_slot_with(Some((back,front)),&mut list);
            gpu.begin_frame();
            gpu.draw_list(&list);
            let pixels=gpu.read_frame();
            png(&dir.join(format!("{}-{}.png",scene.name,if on{"on"}else{"off"})),w,h,&pixels);
            captures.push(pixels);
        }
        if scene.theme!=MosaicTheme::Oled { assert_ne!(captures[0],captures[1],"shadow must be visible"); }
        let mut combined=Vec::with_capacity((w*h*8) as usize);
        for y in 0..h as usize {
            let start=y*w as usize*4;
            let end=start+w as usize*4;
            combined.extend_from_slice(&captures[0][start..end]);
            combined.extend_from_slice(&captures[1][start..end]);
        }
        png(&dir.join(format!("{}-comparison.png",scene.name)),w*2,h,&combined);
        println!("{}: left OFF, right ON, production compositor",scene.name);
    }
}
