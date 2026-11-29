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

// Blur the existing mould mask, not the label or the coloured shell.
// Restrict the visible shadow to the bottom edge (including clear shells).
// Padding is outside the cartridge so the blur is not clipped.
const PAD: usize = 14;
const OFFSET: usize = 5;
fn contact_shadow(mask: &CartFace) -> (Vec<u8>,u32,u32) {
    let (mw,mh) = mask.texels();
    let (mw,mh) = (mw as usize,mh as usize);
    let (w,h) = (mw+2*PAD,mh+2*PAD);
    let mut a = vec![0.0f32; w*h];
    for y in 0..mh {
        for x in 0..mw {
            a[(y+PAD+OFFSET)*w+x+PAD] = mask.rgba[(y*mw+x)*4+3] as f32;
        }
    }
    let kernel: Vec<f32> = (-10i32..=10).map(|d| (-(d*d) as f32/(2.0*3.4*3.4)).exp()).collect();
    let sum: f32 = kernel.iter().sum();
    let mut b = vec![0.0f32; w*h];
    for y in 0..h { for x in 0..w {
        b[y*w+x] = kernel.iter().enumerate().map(|(i,k)| {
            let xx = x as isize+i as isize-10;
            if xx>=0 && xx<w as isize { a[y*w+xx as usize]*k/sum } else { 0.0 }
        }).sum();
    }}
    let mut rgba = vec![0u8;w*h*4];
    for y in mh+PAD-2..h { for x in 0..w {
        let v: f32 = kernel.iter().enumerate().map(|(i,k)| {
            let yy = y as isize+i as isize-10;
            if yy>=0 && yy<h as isize { b[yy as usize*w+x]*k/sum } else { 0.0 }
        }).sum();
        let fade = ((y-(mh+PAD-2)) as f32/2.0).min(1.0);
        rgba[(y*w+x)*4+3]=(v*0.36*fade).round().clamp(0.0,255.0) as u8;
    }}
    (rgba,w as u32,h as u32)
}

fn asset(root: &Path, gpu: &mut Compositor, path: &str) -> TexId {
    let bytes = fs::read(root.join(path)).unwrap();
    let (rgba,w,h) = slot_ui::decode_png(&bytes).unwrap();
    gpu.create_texture(w,h,&rgba)
}

struct Scene {
    name: &'static str, platform: Platform, shelf: usize, theme: MosaicTheme,
    names: [&'static str;3], bars: [&'static str;2],
}

#[test]
fn export_cartridge_shadow_comparison() {
    let dir = PathBuf::from(std::env::var("SHADOW_PREVIEW_DIR").expect("SHADOW_PREVIEW_DIR"));
    fs::create_dir_all(&dir).unwrap();
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let scenes = [
        Scene {name:"snes-original",platform:Platform::Snes,shelf:4,theme:MosaicTheme::Original,
            names:["Super Mario World (USA)","Ninja Gaiden Trilogy (USA)","Super Metroid (USA)"],
            bars:["assets/home/slot_back_snes.png","assets/home/slot_front_snes.png"]},
        Scene {name:"pico8-original",platform:Platform::Pico8,shelf:12,theme:MosaicTheme::Original,
            names:["Alpaca","Breakout Hero","Splore"],
            bars:["assets/home/slot_back_p8.png","assets/home/slot_front_p8.png"]},
        Scene {name:"gba-dark",platform:Platform::Gba,shelf:0,theme:MosaicTheme::Dark,
            names:["Metroid Fusion (USA)","Pokemon Emerald (USA)","Wario Land 4 (USA)"],
            bars:["assets/slot_back_gba_dark.png","assets/slot_front_gba_dark.png"]},
        Scene {name:"gbc-light",platform:Platform::Gbc,shelf:2,theme:MosaicTheme::Light,
            names:["Pokemon Gold (USA)","Pokemon Crystal (USA)","Pokemon Silver (USA)"],
            bars:["assets/slot_back_gbc_light.png","assets/slot_front_gbc_light.png"]},
        Scene {name:"neogeo-dark",platform:Platform::NeoGeo,shelf:13,theme:MosaicTheme::Dark,
            names:["Metal Slug","Metal Slug 2","Metal Slug X"],
            bars:["assets/home/slot_back_neogeo_dark.png","assets/home/slot_front_neogeo_dark.png"]},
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
        for cart in &shelf.carts {
            let face = slot_ui::cart_face_with_material(cart,None);
            let tex = upload(&mut gpu,&face);
            let mask = match slot_ui::body_of(cart) {
                Body::Gba => slot_ui::cart_shadow(),
                Body::Gb(shell) => slot_ui::gb_cart_shadow(shell),
                Body::Home(mould) => slot_ui::home_cart_shadow(mould),
            };
            let (mw,mh) = mask.texels();
            let (rgba,sw,sh) = contact_shadow(&mask);
            let shadow = gpu.create_texture(sw,sh,&rgba);
            shadows.push((tex,shadow,mw as f32,mh as f32,sw as f32,sh as f32));
            faces.push(tex);
        }
        shelf.set_faces(faces);
        shelf.select(1);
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
                        if let Some(&(_,shadow,mw,mh,sw,sh))=shadows.iter().find(|p|p.0==tex) {
                            let (sx,sy)=(w/mw,h/mh);
                            list.push(Draw::Tex{x:x-PAD as f32*sx,y:y-PAD as f32*sy,
                                w:sw*sx,h:sh*sy,tex:shadow,alpha});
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
        assert_ne!(captures[0],captures[1],"shadow must be visible");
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
