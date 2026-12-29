//! Live X11 benchmark. Fence every presentation so a growing queue cannot inflate FPS.
use super::*;

fn cpu_ms() -> f64 {
    let mut usage = std::mem::MaybeUninit::uninit();
    // SAFETY: getrusage initializes the output on success.
    let usage = unsafe {
        assert_eq!(libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()), 0);
        usage.assume_init()
    };
    [usage.ru_utime, usage.ru_stime]
        .iter()
        .map(|t| {
            Duration::new(
                t.tv_sec.unsigned_abs(),
                u32::try_from(t.tv_usec).unwrap() * 1000,
            )
            .as_secs_f64()
                * 1000.
        })
        .sum()
}

pub(super) fn run(
    conn: &RustConnection,
    win: u32,
    gc: u32,
    depth: u8,
    mut host: FrameHost,
    case: &str,
    #[cfg(feature = "gfx-gl")] mut gpu: Option<gl::Gl>,
) -> Result<(), GfxError> {
    let hd = std::env::var_os("BENCH_HIDPI").is_some();
    let ppp = if hd { 1.5 } else { 1. };
    let mut bgra = Vec::new();
    let mut samples = Vec::new();
    let mut resize_sync = Vec::new();
    let mut phases = [0.; 3];
    let mut cpu = 0.;
    let mut wall = Instant::now();
    let period = Duration::from_secs_f64(match case {
        "idle_landing" => 0.5,
        "streaming_markdown" => 1. / 60.,
        _ => 0.,
    });
    let count = if case == "idle_landing" { 10 } else { 100 };
    for i in 0..count + 5 {
        if i == 5 {
            cpu = cpu_ms();
            wall = Instant::now();
        }
        let start = Instant::now();
        let (w, h) = if case == "resize_burst" {
            let step = (i % 32_u32).abs_diff(16);
            let scale = |v| if hd { v * 3 / 2 } else { v };
            (scale(1024 + 36 * step), scale(700 + 260 * step / 16))
        } else if hd {
            (1920, 1200)
        } else {
            (1280, 800)
        };
        if i == 0 || case == "resize_burst" {
            conn.configure_window(win, &ConfigureWindowAux::new().width(w).height(h))
                .map_err(backend_error)?;
            conn.sync().map_err(backend_error)?;
        }
        let configured = start.elapsed();
        scroll(&mut host, case);
        let mut render_cpu = || -> Result<Duration, GfxError> {
            let rgba = host.render(w, h, ppp);
            let paint = start.elapsed();
            rgba_to_bgra(rgba, &mut bgra);
            present_x11(conn, win, gc, depth, w, h, &bgra)?;
            Ok(paint)
        };
        #[cfg(feature = "gfx-gl")]
        let paint = if let Some(gl) = &mut gpu {
            gl.draw(&mut host, w, h, ppp);
            let paint = start.elapsed();
            gl.present()?;
            gl.finish();
            paint
        } else {
            render_cpu()?
        };
        #[cfg(not(feature = "gfx-gl"))]
        let paint = render_cpu()?;
        conn.sync().map_err(backend_error)?;
        let elapsed = start.elapsed();
        if i >= 5 {
            let layout = host.bench_layout;
            phases[0] += layout.as_secs_f64() * 1000.;
            phases[1] += paint.saturating_sub(layout).as_secs_f64() * 1000.;
            phases[2] += (elapsed - paint).as_secs_f64() * 1000.;
            if case == "resize_burst" {
                resize_sync.push((configured + (elapsed - paint)).as_secs_f64() * 1000.);
            }
            samples.push(elapsed.as_secs_f64() * 1000.);
        }
        std::thread::sleep(period.saturating_sub(start.elapsed()));
    }
    let seconds = wall.elapsed().as_secs_f64();
    if !resize_sync.is_empty() {
        resize_sync.sort_by(f64::total_cmp);
        eprintln!(
            "resize configure + present including fences, p50 {:.3} ms",
            resize_sync[(resize_sync.len() - 1) / 2]
        );
    }
    let usage = (cpu_ms() - cpu) / (seconds * 10.);
    samples.sort_by(f64::total_cmp);
    let q = |p: usize| samples[(p * samples.len()).div_ceil(100) - 1];
    let n = f64::from(count);
    println!(
        "{case} {hd} {:.3} {:.3} {:.3} {:.2} {usage:.2} {:.3} {:.3} {:.3}",
        q(50),
        q(95),
        q(99),
        n / seconds,
        phases[0] / n,
        phases[1] / n,
        phases[2] / n
    );
    Ok(())
}

fn scroll(host: &mut FrameHost, case: &str) {
    if case.ends_with("_scroll") {
        let sidebar = case == "dense_sidebar_scroll";
        host.push_event(egui::Event::PointerMoved(egui::pos2(
            if sidebar { 230. } else { 800. },
            550.,
        )));
        host.push_event(egui::Event::MouseWheel {
            phase: egui::TouchPhase::Move,
            unit: egui::MouseWheelUnit::Point,
            delta: egui::vec2(0., if sidebar { -42. } else { 42. }),
            modifiers: egui::Modifiers::NONE,
        });
    }
}
