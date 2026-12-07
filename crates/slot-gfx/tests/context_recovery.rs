#![cfg(all(target_os = "linux", feature = "test-support"))]
use slot_gfx::{Compositor, Draw, ScreenEffect, TestEgl, SRC_H, SRC_W};

#[test]
fn real_context_loss_preserves_texture_ids_pixels_and_settings_and_allows_retry() {
    let surface = TestEgl::new();
    let mut gpu = Compositor::new(&surface).unwrap();
    gpu.enable_context_recovery();
    let first = gpu.create_texture(2, 2, &[255; 16]);
    let second = gpu.create_texture_nearest(2, 2, &[127; 16]);
    gpu.update_texture(first, 1, 1, &[255, 0, 0, 255]);
    assert_eq!(gpu.recovery_bytes(), 20);
    let large = gpu.create_texture(256, 256, &[23, 67, 123, 255].repeat(256 * 256));
    let raw_fingerprint = gpu.recovery_fingerprint().unwrap();
    gpu.pack_static_recovery(large);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while gpu.recovery_bytes() >= 256 * 256 * 4 && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let packed_bytes = gpu.recovery_bytes();
    assert!(packed_bytes < 256 * 256);
    assert_eq!(gpu.recovery_fingerprint().unwrap(), raw_fingerprint);
    gpu.fit((960, 640));
    gpu.set_screen_power(0.8);
    gpu.set_screen_effect(ScreenEffect::Lcd3x);
    gpu.set_blue_light(2);
    gpu.set_picture([0.1, 0.1, 0.8, 0.8]);
    gpu.set_game_source_rect([0.1, 0.1, 0.8, 0.8]);
    gpu.set_paper(1, &[128, 128, 128, 255]);
    let frame = [50, 90, 150, 255].repeat((SRC_W * SRC_H) as usize);
    let items = [
        Draw::Game,
        Draw::Tex {
            x: 0.,
            y: 0.,
            w: 100.,
            h: 100.,
            tex: first,
            alpha: 1.,
        },
        Draw::Turned {
            x: 150.,
            y: 20.,
            w: 100.,
            h: 100.,
            tex: second,
            alpha: 0.8,
            turn: 0.2,
        },
        Draw::Shot { tex: second },
        Draw::Tex { x: 300., y: 50., w: 100., h: 100., tex: large, alpha: 1. },
    ];
    let render = |g: &mut Compositor| {
        g.upload_game(&frame);
        g.begin_frame();
        g.draw_list(&items);
        g.read_frame()
    };
    let before = render(&mut gpu);
    assert!(before.iter().any(|v| *v != 0));
    let retained = gpu.recovery_fingerprint().unwrap();
    drop(surface); // GPU object intentionally survives real context destruction.
    let replacement = TestEgl::new();
    // Force a detectable failed upload transaction, then retry from intact CPU data.
    unsafe { gl::Enable(0xffff_ffff) };
    assert!(gpu.restore_after_context_loss(&replacement).is_err());
    assert!(!gpu.graphics_ready());
    assert_eq!(gpu.recovery_bytes(), packed_bytes + 4);
    assert_eq!(gpu.recovery_fingerprint().unwrap(), retained);
    gpu.restore_after_context_loss(&replacement).unwrap();
    assert!(gpu.graphics_ready());
    assert_eq!(gpu.recovery_fingerprint().unwrap(), retained);
    assert_eq!(before, render(&mut gpu));
    drop(replacement);
    let third = TestEgl::new();
    gpu.restore_after_context_loss(&third).unwrap();
    assert_eq!(before, render(&mut gpu));
    assert_eq!(unsafe { gl::GetError() }, gl::NO_ERROR);
    drop(gpu); // Normal destruction while its owning context is current.
}

#[test]
fn volatile_textures_keep_no_cpu_copy_and_come_back_blank_after_context_loss() {
    let surface = TestEgl::new();
    let mut gpu = Compositor::new(&surface).unwrap();
    gpu.enable_context_recovery();
    let kept = gpu.create_texture(2, 2, &[200; 16]);
    let label = gpu.create_volatile_texture(64, 64, &[90; 64 * 64 * 4]);
    assert!(gpu.is_volatile(label));
    assert!(!gpu.is_volatile(kept));
    // Only the ordinary texture's pixels are held on the CPU.
    assert_eq!(gpu.recovery_bytes(), 16);
    gpu.update_texture(label, 32, 32, &[91; 32 * 32 * 4]);
    gpu.update_texture_region(label, 0, 0, 2, 2, &[1; 16]);
    assert_eq!(gpu.recovery_bytes(), 16);
    gpu.fit((960, 640));
    let draw = |tex| [Draw::Tex { x: 0., y: 0., w: 100., h: 100., tex, alpha: 1. }];
    let render = |g: &mut Compositor, items: &[Draw]| {
        g.begin_frame();
        g.draw_list(items);
        g.read_frame()
    };
    let kept_before = render(&mut gpu, &draw(kept));
    let blank = render(&mut gpu, &[]);
    assert_ne!(render(&mut gpu, &draw(label)), blank);
    drop(surface);
    let replacement = TestEgl::new();
    gpu.restore_after_context_loss(&replacement).unwrap();
    // Same ids; the ordinary one is restored, the volatile one is empty
    // until its owner uploads it again.
    assert_eq!(render(&mut gpu, &draw(kept)), kept_before);
    assert_eq!(render(&mut gpu, &draw(label)), render(&mut gpu, &[]));
    assert!(gpu.is_volatile(label));
    gpu.update_texture(label, 32, 32, &[91; 32 * 32 * 4]);
    assert_ne!(render(&mut gpu, &draw(label)), render(&mut gpu, &[]));
    // release_texture shrinks it to 1x1 but keeps the id usable.
    gpu.release_texture(label);
    assert_eq!(render(&mut gpu, &draw(label)), render(&mut gpu, &[]));
    assert_eq!(unsafe { gl::GetError() }, gl::NO_ERROR);
    drop(gpu);
}
