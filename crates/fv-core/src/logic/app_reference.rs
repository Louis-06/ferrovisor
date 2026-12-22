//! Références figées du lot 3 de l'étape 19h : avant de retirer l'ancien code Swift (Cohérence,
//! redimensionnement, groupes d'applications, transferts de fichiers, capture), un test Swift
//! temporaire a écrit, pour des scénarios pseudo-aléatoires (générateur congruentiel
//! déterministe), chaque décision, chaque texte et chaque nombre. Ce module refait les mêmes
//! scénarios avec le code Rust et compare ligne à ligne (le début de chaque fichier est gardé
//! dans `app_reference/`, avec `FV_REF_FULL=<dossier>` on compare aux fichiers complets).

use std::collections::BTreeSet;

use fv_agent_proto::{Margins, Rect as PixelRect, WindowInfo, WindowKind};

use super::app_groups::{self, ProxyPlanner};
use super::capture as cap;
use super::coherence::*;
use super::file_transfer::{
    self as ft, ClipboardSyncState, DragAnswer, DragOutState, LocalClipboard,
};
use super::resize::*;

struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.0 >> 33
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn chance(&mut self, pct: usize) -> bool {
        self.below(100) < pct
    }
}

/// Petites séries dans le dépôt, séries complètes avec `FV_REF_FULL`.
fn sc(small: usize, full: usize) -> usize {
    if std::env::var("FV_REF_FULL").is_ok() {
        full
    } else {
        small
    }
}

fn shuffle<T>(mut a: Vec<T>, g: &mut Lcg) -> Vec<T> {
    let n = a.len();
    if n > 1 {
        for i in (1..n).rev() {
            let j = g.below(i + 1);
            a.swap(i, j);
        }
    }
    a
}

fn f6(d: f64) -> String {
    format!("{d:.6}")
}
fn rs(r: Rect) -> String {
    format!("{},{},{},{}", f6(r.x), f6(r.y), f6(r.width), f6(r.height))
}
fn sz(s: Size) -> String {
    format!("{}x{}", s.width, s.height)
}
fn opt<T>(v: Option<T>, f: impl Fn(T) -> String) -> String {
    v.map_or("-".to_string(), f)
}
fn act(a: Option<ResizeAction>) -> String {
    match a {
        Some(ResizeAction::SendVirtio(s)) => format!("V:{}", sz(s)),
        Some(ResizeAction::SendAgent(s)) => format!("A:{}", sz(s)),
        None => "-".into(),
    }
}
fn path_name(p: Option<ResizePath>) -> String {
    opt(p, |p| match p {
        ResizePath::Virtio => "virtio".into(),
        ResizePath::Agent => "agent".into(),
    })
}
fn fact(a: Option<FlowAction>) -> String {
    match a {
        Some(FlowAction::SendEnable) => "send".into(),
        Some(FlowAction::Wake) => "wake".into(),
        Some(FlowAction::Activated) => "activated".into(),
        Some(FlowAction::Abort(m)) => format!("abort:{m}"),
        None => "-".into(),
    }
}
fn phase_name(p: FlowPhase) -> &'static str {
    match p {
        FlowPhase::Off => "off",
        FlowPhase::Resizing => "resizing",
        FlowPhase::Enabling => "enabling",
        FlowPhase::On => "on",
    }
}
fn level_name(l: WindowLevelKind) -> &'static str {
    match l {
        WindowLevelKind::Normal => "normal",
        WindowLevelKind::Floating => "floating",
        WindowLevelKind::PopUp => "popUp",
    }
}
fn kind_name(k: WindowKind) -> &'static str {
    match k {
        WindowKind::Normal => "normal",
        WindowKind::Popup => "popup",
        WindowKind::Menu => "menu",
        WindowKind::Tooltip => "tooltip",
        WindowKind::Dialog => "dialog",
    }
}
fn steps(v: &[PointerStep]) -> String {
    v.iter()
        .map(|s| format!("{},{},{}", s.x, s.y, s.buttons))
        .collect::<Vec<_>>()
        .join(";")
}
fn cursor_name(k: Option<ResizeCursorKind>) -> &'static str {
    match k {
        Some(ResizeCursorKind::Horizontal) => "h",
        Some(ResizeCursorKind::Vertical) => "v",
        Some(ResizeCursorKind::DiagonalNwse) => "nwse",
        Some(ResizeCursorKind::DiagonalNesw) => "nesw",
        None => "-",
    }
}
/// Les caractères de contrôle sont écrits `\xNN`.
fn esc(s: &str) -> String {
    let mut o = String::new();
    for c in s.chars() {
        if (c as u32) < 0x20 || c as u32 == 0x7f {
            o.push_str(&format!("\\x{:02x}", c as u32));
        } else {
            o.push(c);
        }
    }
    o
}

// ------------------------------------------------------------------ comparaison

fn reference(name: &str, repo: &'static str) -> String {
    if let Ok(dir) = std::env::var("FV_REF_FULL") {
        return std::fs::read_to_string(format!("{dir}/{name}"))
            .unwrap_or_else(|e| panic!("référence {name} illisible : {e}"));
    }
    repo.to_string()
}

fn compare(name: &str, repo: &'static str, got: &[String]) {
    let want = reference(name, repo);
    let got = format!("{}\n", got.join("\n"));
    let want_lines: Vec<&str> = want.split('\n').collect();
    let got_lines: Vec<&str> = got.split('\n').collect();
    let full = std::env::var("FV_REF_FULL").is_ok();
    // Fichier du dépôt : seul le début est gardé (la dernière ligne peut être coupée).
    let n = if full {
        assert_eq!(
            want_lines.len(),
            got_lines.len(),
            "{name} : nombre de lignes différent"
        );
        want_lines.len()
    } else {
        want_lines.len().saturating_sub(1)
    };
    assert!(
        got_lines.len() >= n,
        "{name} : {} lignes obtenues, {n} attendues",
        got_lines.len()
    );
    for i in 0..n {
        assert_eq!(
            got_lines[i],
            want_lines[i],
            "{name} : ligne {} différente",
            i + 1
        );
    }
}

macro_rules! check {
    ($file:literal, $got:expr) => {
        compare($file, include_str!(concat!("app_reference/", $file)), &$got)
    };
}

// ------------------------------------------------------------------ redimensionnement

fn sizes() -> [Size; 6] {
    [
        Size::new(1600, 900),
        Size::new(1280, 720),
        Size::new(2760, 1688),
        Size::new(1024, 768),
        Size::new(2400, 1500),
        Size::new(3840, 2400),
    ]
}
const DTS: [f64; 7] = [0.05, 0.15, 0.3, 1.0, 3.0, 6.0, 12.0];

fn resize_planner_lines() -> Vec<String> {
    let sizes = sizes();
    let mut out = Vec::new();
    for seed in 0..sc(8, 24) {
        let mut g = Lcg(seed as u64 + 11);
        let rem = match seed % 3 {
            0 => Some(ResizePath::Agent),
            1 => Some(ResizePath::Virtio),
            _ => None,
        };
        let vo = seed % 5 == 4;
        let limit = (seed % 7 == 3).then_some(DRIVER_PIXEL_LIMIT);
        let mut p = ResizePlanner::new(rem, vo, limit);
        p.allows_reduction = seed % 4 != 3;
        out.push(format!(
            "# planner seed {seed} rem={} vo={vo} limit={} red={}",
            path_name(rem),
            opt(limit, |l| l.to_string()),
            p.allows_reduction
        ));
        let mut now = 0.0;
        let mut frame_size = sizes[1];
        let mut count = 0u64;
        let mut agent = true;
        for step in 0..sc(60, 300) {
            now += DTS[g.below(DTS.len())];
            p.take_notes();
            let mut ev: Vec<String> = Vec::new();
            if g.chance(12) {
                let s = sizes[g.below(sizes.len())];
                p.want(s, now);
                ev.push(format!("want {}", sz(s)));
            }
            if g.chance(3) {
                p.clear_wanted();
                ev.push("clear".into());
            }
            if g.chance(4) {
                p.retry_rejected(now);
                ev.push("retry".into());
            }
            if g.chance(3) {
                p.window_opened(now);
                ev.push("open".into());
            }
            if g.chance(8) {
                let ok = g.chance(30);
                p.agent_resolution_result(ok, now);
                ev.push(format!("agentres {ok}"));
            }
            if g.chance(10) {
                agent = !agent;
                ev.push(format!("agent {agent}"));
            }
            if g.chance(15) {
                frame_size = sizes[g.below(sizes.len())];
                count += 1;
                ev.push(format!("frame {}", sz(frame_size)));
            } else if g.chance(5) {
                count += 1;
                ev.push("bump".into());
            }
            let a = p.poll(
                now,
                FrameState {
                    size: frame_size,
                    resize_count: count,
                },
                agent,
            );
            out.push(format!(
                "{step} t={} [{}] -> {} rem={} lim={} busy={}",
                f6(now),
                ev.join(";"),
                act(a),
                path_name(p.remembered),
                opt(p.pixel_limit, |l| l.to_string()),
                p.is_busy()
            ));
            for n in p.take_notes() {
                out.push(format!("   | {n}"));
            }
        }
    }
    out
}

fn resize_driver_lines() -> Vec<String> {
    let sizes = sizes();
    let mut out = Vec::new();
    for seed in 0..sc(6, 12) {
        let mut g = Lcg(seed as u64 + 101);
        let mut d = ResizeDriver::new(ResizePlanner::new(
            (seed % 2 != 0).then_some(ResizePath::Agent),
            false,
            None,
        ));
        let mut now = 0.0;
        let mut agent = seed % 3 != 0;
        let mut failures = 0u64;
        let mut frame_size = sizes[1];
        let mut count = 0u64;
        d.attach(now, agent, failures);
        out.push(format!("# driver seed {seed}"));
        for step in 0..sc(60, 250) {
            now += DTS[g.below(DTS.len())];
            d.planner.take_notes();
            if g.chance(10) {
                let s = sizes[g.below(sizes.len())];
                d.planner.want(s, now);
            }
            if g.chance(8) {
                agent = !agent;
            }
            if g.chance(8) {
                failures += 1;
            }
            if g.chance(12) {
                frame_size = sizes[g.below(sizes.len())];
                count += 1;
            }
            let a = d.tick(
                now,
                FrameState {
                    size: frame_size,
                    resize_count: count,
                },
                agent,
                failures,
                seed % 6 == 5,
                seed % 4 != 1,
            );
            out.push(format!(
                "{step} {} rem={} busy={}",
                act(a),
                path_name(d.planner.remembered),
                d.planner.is_busy()
            ));
            for n in d.planner.take_notes() {
                out.push(format!("   | {n}"));
            }
        }
    }
    out
}

// ------------------------------------------------------------------ cohérence

fn win_info(g: &mut Lcg, id: u64, z: u32) -> WindowInfo {
    let kinds = [
        WindowKind::Normal,
        WindowKind::Normal,
        WindowKind::Normal,
        WindowKind::Popup,
        WindowKind::Menu,
        WindowKind::Tooltip,
        WindowKind::Dialog,
    ];
    let k = kinds[g.below(kinds.len())];
    let grab = if g.chance(40) {
        let left = g.below(60) as u32;
        let top = g.below(60) as u32;
        let right = g.below(60) as u32;
        let bottom = g.below(60) as u32;
        Margins {
            left,
            top,
            right,
            bottom,
        }
    } else {
        Margins::default()
    };
    let title = format!("w{id}{}", if g.chance(10) { "b" } else { "" });
    let x = g.below(2000) as i32 - 100;
    let y = g.below(1200) as i32 - 50;
    let width = g.below(900) as u32;
    let height = g.below(700) as u32;
    let topmost = g.chance(10);
    let foreground = g.chance(20);
    let minimized = g.chance(10);
    WindowInfo {
        id,
        pid: 1,
        title,
        rect: PixelRect {
            x,
            y,
            width,
            height,
        },
        z,
        kind: k,
        owner: 0,
        topmost,
        foreground,
        minimized,
        grab,
        exe_path: String::new(),
        app_name: String::new(),
        app_id: String::new(),
    }
}

fn spec_line(s: &WindowSpec) -> String {
    format!(
        "{} {} {} {} z={} {} fg={} ins={},{},{},{} key={} ign={}",
        s.id,
        s.title,
        rs(s.frame),
        level_name(s.level),
        s.z,
        kind_name(s.kind),
        s.foreground,
        f6(s.insets.left),
        f6(s.insets.top),
        f6(s.insets.right),
        f6(s.insets.bottom),
        s.can_become_key(),
        s.ignores_mouse()
    )
}

fn layout_lines() -> Vec<String> {
    let mut out = Vec::new();
    let screens = [
        Rect::new(0.0, 0.0, 1440.0, 900.0),
        Rect::new(10.0, 20.0, 1000.0, 500.0),
        Rect::new(0.0, 0.0, 1512.0, 982.0),
        Rect::new(-300.0, 40.0, 1728.0, 1117.0),
    ];
    let fbs = [
        Size::new(2880, 1800),
        Size::new(1000, 500),
        Size::new(3024, 1964),
        Size::new(3456, 2234),
    ];
    let mut g = Lcg(7);
    for (i, s) in screens.iter().enumerate() {
        let l = CoherenceLayout {
            screen_frame: *s,
            framebuffer: fbs[i],
        };
        out.push(format!(
            "# layout {} {}×{} valid={} scaleX={} scaleY={} pct={}",
            rs(*s),
            fbs[i].width,
            fbs[i].height,
            l.is_valid(),
            f6(l.scale_x()),
            f6(l.scale_y()),
            l.display_scale_percent()
        ));
        for _ in 0..sc(15, 60) {
            let x = g.below(3400) as i32 - 200;
            let y = g.below(2000) as i32 - 100;
            let w = g.below(1500) as u32;
            let h = g.below(1200) as u32;
            let left = g.below(50) as u32;
            let top = g.below(50) as u32;
            let right = g.below(50) as u32;
            let bottom = g.below(50) as u32;
            let r = PixelRect {
                x,
                y,
                width: w,
                height: h,
            };
            let f = l.mac_frame(r);
            let (fg, ins) = l.mac_frame_grab(
                r,
                Margins {
                    left,
                    top,
                    right,
                    bottom,
                },
            );
            out.push(format!(
                "rect {x},{y},{w},{h} -> {} | {} ins={},{},{},{}",
                rs(f),
                rs(fg),
                f6(ins.left),
                f6(ins.top),
                f6(ins.right),
                f6(ins.bottom)
            ));
        }
        for _ in 0..sc(15, 60) {
            let px = g.below(5000) as f64 / 2.0 - 500.0;
            let py = g.below(4000) as f64 / 2.0 - 400.0;
            let w = l.windows_point(Point { x: px, y: py });
            out.push(format!("pt {},{} -> {},{}", f6(px), f6(py), w.x, w.y));
        }
        for _ in 0..sc(6, 20) {
            let v = Rect::new(
                g.below(200) as f64,
                g.below(150) as f64,
                g.below(1700) as f64,
                g.below(1100) as f64,
            );
            let w = l.work_area_visible(v);
            out.push(format!(
                "work {} -> {},{},{},{}",
                rs(v),
                w.x,
                w.y,
                w.width,
                w.height
            ));
        }
        let wf = Rect::new(50.0, 30.0, 800.0, 600.0);
        let o = l.framebuffer_origin(wf);
        out.push(format!(
            "origin {},{} pts={},{}",
            f6(o.x),
            f6(o.y),
            f6(l.screen_frame.width),
            f6(l.screen_frame.height)
        ));
    }
    let bad = CoherenceLayout {
        screen_frame: Rect::ZERO,
        framebuffer: Size::new(0, 0),
    };
    out.push(format!(
        "invalid {} {} {} {}",
        bad.is_valid(),
        rs(bad.mac_frame(PixelRect {
            x: 1,
            y: 2,
            width: 3,
            height: 4
        })),
        bad.windows_point(Point { x: 5.0, y: 5.0 }).x,
        bad.work_area_visible(Rect::ZERO).width
    ));
    let frame = Rect::new(0.0, 0.0, 1512.0, 982.0);
    for _ in 0..sc(40, 200) {
        let vis = if g.chance(10) {
            Rect::ZERO
        } else {
            Rect::new(
                g.below(100) as f64,
                g.below(100) as f64,
                (1400 + g.below(200)) as f64,
                (850 + g.below(150)) as f64,
            )
        };
        let f = if g.chance(5) { Rect::ZERO } else { frame };
        let safe = g.below(40) as f64;
        let menu = g.below(40) as f64;
        let auto = g.chance(40);
        let m = ScreenMetrics {
            frame: f,
            visible_frame: vis,
            safe_area_top: safe,
            menu_bar_height: menu,
            dock_auto_hide: auto,
        };
        out.push(format!(
            "usable {} {} {} {} {} -> {}",
            rs(m.frame),
            rs(m.visible_frame),
            f6(safe),
            f6(menu),
            auto,
            rs(usable_frame(&m))
        ));
    }
    out
}

fn specs_lines() -> Vec<String> {
    let mut sp = Vec::new();
    let layout = CoherenceLayout {
        screen_frame: Rect::new(0.0, 0.0, 1440.0, 900.0),
        framebuffer: Size::new(2880, 1800),
    };
    let mut gs = Lcg(99);
    let mut prev: Vec<WindowSpec> = Vec::new();
    for step in 0..sc(60, 300) {
        let ids0 = shuffle((1..=14u64).collect(), &mut gs);
        let take = gs.below(10);
        let ids: Vec<u64> = ids0.into_iter().take(take).collect();
        let mut list = Vec::new();
        for (z, id) in ids.iter().enumerate() {
            let extra = if gs.chance(70) { 0 } else { gs.below(3) as u64 };
            let mut local = Lcg(id.wrapping_mul(31).wrapping_add(extra));
            list.push(win_info(&mut local, *id, z as u32));
        }
        let specs = specs_from(&list, &layout);
        let p = plan(&prev, &specs);
        sp.push(format!("# step {step}"));
        for s in &specs {
            sp.push(format!("  spec {}", spec_line(s)));
        }
        let ids_of = |v: &[WindowSpec]| v.iter().map(|s| s.id).collect::<Vec<_>>();
        sp.push(format!(
            "  created={:?} updated={:?} removed={:?} front={:?} fg={} empty={}",
            ids_of(&p.created),
            ids_of(&p.updated),
            p.removed,
            p.order_front,
            opt(p.new_foreground, |v| v.to_string()),
            p.is_empty()
        ));
        let open: Vec<u64> = (1..=16u64).filter(|_| gs.chance(50)).collect();
        sp.push(format!("  ghosts={:?}", ghosts(&open, &specs)));
        prev = specs;
    }
    sp
}

fn flow_lines() -> Vec<String> {
    let mut fo = Vec::new();
    let sizes_f = [
        Size::new(2880, 1800),
        Size::new(1024, 768),
        Size::new(3024, 1964),
    ];
    for seed in 0..sc(8, 30) as u64 {
        let mut gf = Lcg(seed + 500);
        let mut flow = CoherenceFlow::new();
        let mut now = 0.0;
        fo.push(format!("# flow seed {seed}"));
        flow.begin(sizes_f[0], now);
        for step in 0..sc(60, 220) {
            now += [0.1, 0.3, 0.7, 1.0, 2.0, 4.0][gf.below(6)];
            let mut ev: Vec<String> = Vec::new();
            if gf.chance(4) {
                let s = sizes_f[gf.below(3)];
                flow.begin(s, now);
                ev.push("begin".into());
            }
            if gf.chance(5) {
                let s = sizes_f[gf.below(3)];
                flow.retarget(s, now);
                ev.push("retarget".into());
            }
            if gf.chance(10) {
                let ok = gf.chance(80);
                let en = gf.chance(70);
                let msg = if gf.chance(50) { "" } else { "m" };
                flow.agent_result(ok, en, msg);
                ev.push(format!("result {ok} {en} {msg}"));
            }
            if gf.chance(2) {
                flow.end();
                ev.push("end".into());
            }
            let frame = if gf.chance(60) {
                flow.target()
            } else {
                sizes_f[gf.below(3)]
            };
            let connected = gf.chance(97);
            let busy = gf.chance(15);
            let a = flow.poll(now, frame, connected, busy);
            fo.push(format!(
                "{step} [{}] frame={} -> {} phase={} target={} active={}",
                ev.join(";"),
                sz(frame),
                fact(a),
                phase_name(flow.phase()),
                sz(flow.target()),
                flow.is_active()
            ));
        }
    }
    fo
}

fn mouse_lines() -> Vec<String> {
    let mut mo = Vec::new();
    for seed in 0..sc(5, 20) as u64 {
        let mut gm = Lcg(seed + 900);
        let mut seq = PointerSequencer::new();
        let mut drag = DragRelay::new();
        let mut gate = WindowsSeqGate::new();
        let mut thr = WakeThrottle::new();
        mo.push(format!("# mouse seed {seed}"));
        let mut stamp = 1.0;
        for step in 0..sc(100, 200) {
            let x = gm.below(3000) as i32;
            let y = gm.below(2000) as i32;
            let bit = 1u8 << gm.below(3);
            match gm.below(11) {
                0 => {
                    let d = gm.chance(50);
                    mo.push(format!("{step} move {}", steps(&seq.mov(x, y, d))));
                }
                1 => mo.push(format!("{step} press {}", steps(&seq.press(bit, x, y)))),
                2 => mo.push(format!("{step} release {}", steps(&seq.release(bit, x, y)))),
                3 => mo.push(format!(
                    "{step} releaseAll {}",
                    steps(&seq.release_all(x, y))
                )),
                4 => {
                    drag.press(bit);
                    mo.push(format!("{step} dpress {}", drag.held()));
                }
                5 => {
                    if gm.chance(50) {
                        stamp += 0.1;
                    }
                    let r = drag.accept_drag(stamp);
                    mo.push(format!("{step} dacceptDrag {r} held={}", drag.held()));
                }
                6 => {
                    if gm.chance(50) {
                        stamp += 0.1;
                    }
                    let r = drag.accept_release(bit, stamp);
                    mo.push(format!("{step} dacceptRelease {r} held={}", drag.held()));
                }
                7 => {
                    let pressed = gm.below(8) as u8;
                    let lost = drag.lost(pressed);
                    mo.push(format!(
                        "{step} dlost {lost} held={} active={}",
                        drag.held(),
                        drag.is_active()
                    ));
                }
                8 => {
                    if gm.chance(20) {
                        drag.reset();
                    }
                    mo.push(format!(
                        "{step} buttons {} held={}",
                        seq.buttons(),
                        drag.held()
                    ));
                }
                9 => {
                    let s = gm.below(30) as u64;
                    mo.push(format!("{step} gate {}", gate.accept(s)));
                }
                _ => {
                    let t = gm.below(400) as f64 / 10.0;
                    mo.push(format!("{step} wake {}", thr.allow(t, 10.0)));
                }
            }
        }
    }
    for _ in 0..sc(2, 5) {
        let mut h = AppWindowHider::new();
        let mut gh = Lcg(mo.len() as u64);
        mo.push("# hider".into());
        for _ in 0..40 {
            if gh.chance(60) {
                let n = gh.below(4);
                let mut ws = Vec::new();
                for _ in 0..n {
                    let id = gh.below(6) as u64;
                    let alpha = [0.0, 0.3, 0.5, 0.9, 1.0][gh.below(5)];
                    let ig = gh.chance(50);
                    ws.push(SavedWindow {
                        id,
                        alpha,
                        ignores_mouse: ig,
                    });
                }
                let shown: Vec<String> = ws
                    .iter()
                    .map(|w| format!("{}:{:?}:{}", w.id, w.alpha, w.ignores_mouse))
                    .collect();
                let hidden = h.hide(&ws);
                mo.push(format!(
                    "hide {shown:?} -> {hidden:?} hiding={}",
                    h.is_hiding()
                ));
            } else {
                let r: Vec<String> = h
                    .restore()
                    .iter()
                    .map(|w| format!("{}:{:?}:{}", w.id, w.alpha, w.ignores_mouse))
                    .collect();
                mo.push(format!("restore {r:?} hiding={}", h.is_hiding()));
            }
        }
    }
    mo
}

fn misc_lines() -> Vec<String> {
    let mut so = Vec::new();
    let chars: [Option<&str>; 13] = [
        None,
        Some("q"),
        Some("Q"),
        Some("h"),
        Some("c"),
        Some("C"),
        Some("f"),
        Some("a"),
        Some(" "),
        Some("é"),
        Some("ab"),
        Some("1"),
        Some("`"),
    ];
    let flag_sets = [
        (false, false),
        (true, false),
        (true, true),
        (false, true),
        (true, false),
        (true, false),
    ];
    for code in 0..128u16 {
        for (fl, (command, control)) in flag_sets.iter().enumerate() {
            let bits: String = chars
                .iter()
                .map(|c| {
                    if reserved_by_mac(code, *c, *command, *control) {
                        '1'
                    } else {
                        '0'
                    }
                })
                .collect();
            so.push(format!(
                "{code} {fl} {} {bits}",
                reserved_by_key_code(code, *command, *control)
            ));
        }
    }
    let bounds_list = [
        Rect::new(0.0, 0.0, 208.0, 154.0),
        Rect::new(5.0, 7.0, 640.0, 480.0),
        Rect::new(0.0, 0.0, 30.0, 20.0),
    ];
    let ins_list = [
        GrabInsets {
            left: 4.0,
            top: 0.0,
            right: 4.0,
            bottom: 4.0,
        },
        GrabInsets {
            left: 24.0,
            top: 24.0,
            right: 24.0,
            bottom: 24.0,
        },
        GrabInsets::default(),
        GrabInsets {
            left: 0.0,
            top: 6.0,
            right: 0.0,
            bottom: 0.0,
        },
    ];
    for b in bounds_list {
        for ins in ins_list {
            let rects = cursor_rects(b, ins, 3.0, 12.0);
            let list: Vec<String> = rects
                .iter()
                .map(|(r, k)| format!("{}={}", rs(*r), cursor_name(Some(*k))))
                .collect();
            so.push(format!(
                "rects {} {},{},{},{}: {}",
                rs(b),
                f6(ins.left),
                f6(ins.top),
                f6(ins.right),
                f6(ins.bottom),
                list.join(" ")
            ));
            so.push(format!(
                "exp {} vis={} zero={}",
                rs(ins.expanding(b)),
                rs(ins.visible_in(b)),
                ins.is_zero()
            ));
            let mut gk = Lcg(5);
            for _ in 0..sc(20, 80) {
                let px = gk.below(700) as f64 / 2.0 - 10.0;
                let py = gk.below(500) as f64 / 2.0 - 10.0;
                so.push(format!(
                    "kind {},{} {}",
                    f6(px),
                    f6(py),
                    cursor_name(cursor_kind(Point { x: px, y: py }, b, ins))
                ));
            }
        }
    }
    so
}

// ------------------------------------------------------------------ groupes, transferts

fn groups_lines() -> Vec<String> {
    let mut out = Vec::new();
    let exes = [
        "",
        r"C:\Windows\notepad.exe",
        r"C:\WINDOWS\NOTEPAD.EXE",
        r"C:\Program Files\Edge\msedge.exe",
        "/usr/bin/tool.v2.exe",
        "noext",
        r"C:\x\.hidden",
    ];
    let names = ["", "Bloc-notes", "  Edge ", "\t", "Outil"];
    let app_ids = ["", "", "Chrome._crx_pwa", "A!B"];
    let kinds = [
        WindowKind::Normal,
        WindowKind::Normal,
        WindowKind::Normal,
        WindowKind::Popup,
        WindowKind::Menu,
        WindowKind::Tooltip,
        WindowKind::Dialog,
    ];
    let mut g = Lcg(2024);
    for step in 0..sc(40, 150) {
        let mut list = Vec::new();
        let n = g.below(10);
        for i in 0..n {
            let z = g.below(8) as u32;
            let kind = kinds[g.below(kinds.len())];
            let owner = if g.chance(20) { 5 } else { 0 };
            let foreground = g.chance(20);
            let minimized = g.chance(25);
            let exe = exes[g.below(exes.len())];
            let name = names[g.below(names.len())];
            let app_id = app_ids[g.below(app_ids.len())];
            list.push(WindowInfo {
                id: i as u64 + 1,
                pid: 1,
                title: format!("t{i}"),
                rect: PixelRect {
                    x: 0,
                    y: 0,
                    width: 10,
                    height: 10,
                },
                z,
                kind,
                owner,
                topmost: false,
                foreground,
                minimized,
                grab: Margins::default(),
                exe_path: exe.into(),
                app_name: name.into(),
                app_id: app_id.into(),
            });
        }
        out.push(format!("# groups {step}"));
        for gr in app_groups::groups_from(&list) {
            let wins: Vec<String> = gr
                .windows
                .iter()
                .map(|w| {
                    format!(
                        "{}:{}:{}:{}:{}:{}",
                        w.id, w.title, w.z, w.minimized, w.owned, w.foreground
                    )
                })
                .collect();
            out.push(format!(
                "  {}|{}|{}|{}|{}",
                gr.key,
                gr.name,
                gr.exe_path,
                gr.app_id,
                wins.join(",")
            ));
            let menu: Vec<u64> = gr.menu_windows().iter().map(|w| w.id).collect();
            out.push(format!(
                "    menu={menu:?} close={:?} act={}",
                gr.close_order(),
                opt(gr.activation_target(), |t| format!(
                    "{}:{}",
                    t.id, t.restore
                ))
            ));
        }
    }
    let lists: [Vec<&str>; 4] = [vec![], vec![""], vec!["", "  Bloc-notes "], vec!["x"]];
    for n in &lists {
        for e in exes {
            out.push(format!(
                "name {n:?} {e} -> {}",
                app_groups::display_name(n, e)
            ));
        }
    }
    out
}

fn proxy_lines() -> Vec<String> {
    let mut po = Vec::new();
    let keys = ["a", "b", "c", "d", "e"];
    for seed in 0..sc(6, 20) as u64 {
        let mut gp = Lcg(seed + 300);
        let mut p = ProxyPlanner::new();
        if seed % 4 == 3 {
            p.max_proxies = 2;
        }
        let mut now = 0.0;
        po.push(format!("# proxy seed {seed}"));
        for step in 0..sc(100, 200) {
            now += [0.1, 0.2, 0.5, 1.0, 2.0][gp.below(5)];
            let present: Vec<String> = keys
                .iter()
                .filter(|_| gp.chance(55))
                .map(|s| s.to_string())
                .collect();
            let ready: BTreeSet<String> = keys
                .iter()
                .filter(|_| gp.chance(50))
                .map(|s| s.to_string())
                .collect();
            if gp.chance(8) {
                let k = keys[gp.below(keys.len())];
                p.exited(k);
                po.push(format!("exited {k}"));
            }
            let mut acts: Vec<String> = p
                .step(now, &present, &ready)
                .into_iter()
                .map(|a| match a {
                    app_groups::ProxyAction::Launch(k) => format!("launch:{k}"),
                    app_groups::ProxyAction::Quit(k) => format!("quit:{k}"),
                })
                .collect();
            acts.sort();
            po.push(format!(
                "{step} {present:?} {acts:?} running={:?}",
                p.running()
            ));
            if gp.chance(1) {
                po.push(format!("stopAll {:?}", p.stop_all()));
            }
        }
    }
    po
}

fn lc(c: Option<LocalClipboard>) -> String {
    match c {
        Some(LocalClipboard::Text(t)) => format!("text:{t}"),
        Some(LocalClipboard::Files(f)) => format!("files:{}", f.join(",")),
        None => "-".into(),
    }
}

fn transfer_lines() -> Vec<String> {
    let mut to = Vec::new();
    let mut vals: Vec<u64> = vec![
        0,
        1,
        999,
        1000,
        1001,
        1499,
        1500,
        1549,
        1550,
        9949,
        9950,
        9999,
        10_000,
        99_499,
        99_500,
        999_999,
        1_000_000,
        40_000_000,
        999_499_999,
        999_500_000,
        2_300_000_000,
        5_000_000_000_000,
        999_999_999_999_999,
        1_000_000_000_000_000,
        u64::MAX,
    ];
    let mut gt = Lcg(3);
    for _ in 0..sc(40, 300) {
        let a = gt.next();
        let b = gt.below(25) as u32;
        vals.push(a << b);
    }
    for v in vals {
        to.push(format!("size {v} {}", ft::size_text(v)));
        let total = if gt.chance(10) {
            0
        } else {
            v.wrapping_add(gt.below(1000) as u64)
        };
        to.push(format!(
            "prog {v}/{total} {} {}",
            ft::progress_text(v, total),
            opt(ft::fraction(v, total), f6)
        ));
        to.push(format!("pre {v} {}", ft::should_precopy(v)));
    }
    for m in [
        "",
        "  ",
        "annulé",
        " annulé \n",
        "copie impossible (87)",
        "x\ny",
    ] {
        let a = ft::failure_alert(m);
        to.push(format!(
            "alert [{m}] {}",
            a.map_or("-".to_string(), |(t, x)| format!("{t}|{}", esc(&x)))
        ));
    }
    for c in [0u64, 1, 2, 17] {
        to.push(format!("title {c} {}", ft::progress_title(c)));
    }
    for seed in 0..sc(5, 20) as u64 {
        let mut gd = Lcg(seed + 700);
        let mut s = DragOutState::new();
        to.push(format!("# dragout {seed}"));
        for step in 0..sc(80, 150) {
            match gd.below(7) {
                0 => {
                    s.mouse_down();
                    to.push(format!("{step} down"));
                }
                1 => {
                    let inside = gd.chance(50);
                    to.push(format!("{step} dragged {}", s.mouse_dragged(inside)));
                }
                2 => {
                    s.probe_sent(gd.below(5) as u64);
                    to.push(format!(
                        "{step} sent probing={}",
                        opt(s.probing(), |v| v.to_string())
                    ));
                }
                3 => {
                    let seq = gd.below(5) as u64;
                    let has = gd.chance(60);
                    let a = match s.answered(seq, has) {
                        DragAnswer::BeginSession => "begin",
                        DragAnswer::Ignore => "ignore",
                    };
                    to.push(format!("{step} answered {a}"));
                }
                4 => {
                    let r = s.mouse_up();
                    to.push(format!("{step} up {}", opt(r, |v| v.to_string())));
                }
                5 => {
                    s.session_started();
                    to.push(format!("{step} started"));
                }
                _ => to.push(format!(
                    "{step} state {} {}",
                    s.pressed(),
                    opt(s.probing(), |v| v.to_string())
                )),
            }
        }
    }
    for seed in 0..sc(5, 20) as u64 {
        let mut gc = Lcg(seed + 800);
        let mut s = ClipboardSyncState::new(gc.below(5) as i64);
        to.push(format!("# clip {seed}"));
        let mut cc = 0i64;
        for step in 0..sc(80, 150) {
            if gc.chance(40) {
                cc += gc.below(3) as i64;
            }
            if gc.chance(15) {
                s.record_own_write(cc + gc.below(2) as i64);
                to.push(format!("{step} own"));
            }
            let text: Option<String> = if gc.chance(20) {
                None
            } else if gc.chance(20) {
                Some(String::new())
            } else {
                Some(format!("t{}", gc.below(3)))
            };
            let files: Vec<String> = if gc.chance(30) {
                vec![format!("/tmp/f{}", gc.below(3))]
            } else {
                vec![]
            };
            to.push(format!(
                "{step} cc={cc} {}",
                lc(s.local_change(cc, text.as_deref(), &files))
            ));
        }
    }
    to
}

// ------------------------------------------------------------------ capture

fn tone_name(t: cap::Tone) -> &'static str {
    use cap::Tone::*;
    match t {
        Plain => "plain",
        Dns => "dns",
        Web => "web",
        Secure => "secure",
        Local => "local",
        Icmp => "icmp",
        Windows => "windows",
        Blocked => "blocked",
        Cable => "cable",
        Lost => "lost",
    }
}

fn dump_tree(t: &[cap::TreeItem]) -> String {
    t.iter()
        .map(|i| {
            format!(
                "({} {} {} {}{})",
                i.id,
                i.label,
                i.offset,
                i.length,
                i.children
                    .as_ref()
                    .map_or(String::new(), |c| format!(" [{}]", dump_tree(c)))
            )
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn capture_lines() -> Vec<String> {
    let mut out = Vec::new();
    let protos = [
        "DNS", "HTTP", "TLS", "QUIC", "ARP", "DHCP", "ICMP", "ICMPv6", "SMB", "SMB2", "TCP", "UDP",
        "", "xx",
    ];
    let verdicts = ["pass", "firewall", "cable", "loss", "", "other"];
    for pr in protos {
        for v in verdicts {
            out.push(format!(
                "tone [{pr}] [{v}] {} {} {} tcp={}",
                tone_name(cap::tone(v, pr)),
                opt(cap::verdict_text(v), |s| s.to_string()),
                opt(cap::verdict_explanation(v), |s| s.to_string()),
                cap::is_tcp_flow(pr)
            ));
        }
    }
    for d in ["out", "in", "network", "gw", ""] {
        out.push(format!("dir [{d}] {}", cap::direction_text(d)));
    }
    let mut g = Lcg(42);
    for _ in 0..sc(30, 200) {
        let a = g.next() << g.below(20) as u32;
        let b = g.next() << g.below(20) as u32;
        out.push(format!("time {a} {b} {}", cap::relative_time(a, b)));
        let n = g.next() >> g.below(40) as u32;
        out.push(format!("grouped {n} {}", cap::grouped(n)));
    }
    for n in [
        0u64,
        1,
        9,
        10,
        99,
        100,
        999,
        1000,
        1001,
        12345,
        123456,
        1234567,
        u64::MAX,
    ] {
        out.push(format!("grouped {n} {}", cap::grouped(n)));
    }
    for target in [
        "Capture · app3d",
        "···",
        "VM app3d carte 1",
        "réseau Été",
        "A  B--C",
        "-x-",
        "",
        "日本語 test",
        "Ünï",
    ] {
        out.push(format!("export [{target}] {}", cap::export_name(target)));
    }
    for i in 0..sc(20, 60) {
        let file = match i % 3 {
            0 => None,
            1 => Some("/tmp/x/c.pcapng".to_string()),
            _ => Some("rel.pcapng".to_string()),
        };
        let running = i % 2 == 0;
        let seen = g.next() >> g.below(40) as u32;
        let matched = if i % 4 == 0 {
            5
        } else {
            g.next() >> g.below(40) as u32
        };
        let blocked = g.below(3) as u64 * (g.next() >> 40);
        let overwritten = g.below(2) as u64 * 77777;
        let file_packets = g.next() >> g.below(40) as u32;
        let file_dropped = g.below(2) as u64 * 3000;
        let st = cap::StatusSummary {
            running,
            seen,
            matched,
            blocked,
            overwritten,
            file: file.clone(),
            file_packets,
            file_dropped,
            file_error: (i % 5 == 0).then(|| "disque plein".to_string()),
        };
        let st2 = cap::StatusSummary {
            matched: if i % 4 == 0 { seen } else { matched },
            ..st.clone()
        };
        out.push(format!("status {}", cap::status_text(&st)));
        out.push(format!("status {}", cap::status_text(&st2)));
    }
    for i in 0..sc(30, 150) {
        let n = g.below(14);
        let mut lines = Vec::new();
        for j in 0..n {
            let offset = g.below(100) as u32;
            let len = g.below(30) as u32;
            let depth = g.below(5) as u32;
            lines.push(cap::TreeLine {
                label: format!("n{j}"),
                offset,
                len,
                depth,
            });
        }
        out.push(format!("tree {i} {}", dump_tree(&cap::tree(&lines))));
    }
    for i in 0..sc(20, 80) {
        let n = g.below(70);
        let bytes: Vec<u8> = (0..n).map(|_| g.below(256) as u8).collect();
        let hl: Option<(u32, u32)> = if g.chance(60) {
            let a = g.below(80) as u32;
            let len = g.below(30) as u32;
            Some((a, a + len))
        } else {
            None
        };
        out.push(format!(
            "hex {i} {}",
            hl.map_or("-".to_string(), |(a, b)| format!("{a}..<{b}"))
        ));
        for l in cap::hex_lines(&bytes, hl) {
            out.push(format!(
                "  {}|{}|{}|{}|{}",
                l.id,
                l.offset,
                l.hex,
                l.ascii,
                l.highlight
                    .map_or("-".to_string(), |(a, b)| format!("{a}...{b}"))
            ));
        }
    }
    let mut chunks = Vec::new();
    for i in 0..30usize {
        let data: Vec<u8> = match i % 4 {
            0 => "Héllo wörld\r\n\t".as_bytes().to_vec(),
            1 => {
                let n = g.below(40);
                (0..n).map(|_| g.below(256) as u8).collect()
            }
            2 => "ok\u{7f}\n".as_bytes().to_vec(),
            _ => vec![0xc3, 0x28, 0x41, 0x0d, 0x0a, 0x09],
        };
        let gap_before = g.below(3) as u64 * 7;
        chunks.push(cap::StreamChunk {
            dir: (i % 2) as u8,
            data,
            gap_before,
        });
    }
    for truncated in [false, true] {
        let info = cap::StreamSummary {
            client: "10.0.2.15:5000".into(),
            server: "93.184.216.34:80".into(),
            packets: 6,
            client_bytes: 18_000,
            server_bytes: 5,
            truncated,
        };
        out.push(format!("title {}", cap::stream_title(&info)));
        for hex in [false, true] {
            for b in cap::stream_blocks(&chunks, hex) {
                out.push(format!(
                    "blk {hex} {} {} {} {}",
                    b.id,
                    b.dir,
                    b.gap_before,
                    esc(&b.text)
                ));
            }
        }
        out.push(format!("plain {}", esc(&cap::stream_plain_text(&chunks))));
    }
    for vr in [true, false] {
        for net in [true, false] {
            out.push(format!(
                "start {vr} {net} {}",
                opt(cap::start_block(vr, net), |s| s.to_string())
            ));
        }
    }
    for t in [
        "",
        "   ",
        "port 53 and host 10.0.2.15",
        "host 10.0.2",
        "tcp and (port 80",
        "  tcp  ",
    ] {
        out.push(format!(
            "filter [{t}] {}",
            opt(cap::filter_problem(t), |s| s)
        ));
    }
    out
}

// ------------------------------------------------------------------ tests

#[test]
fn reference_resize_planner() {
    check!("resize_planner.txt", resize_planner_lines());
}
#[test]
fn reference_resize_driver() {
    check!("resize_driver.txt", resize_driver_lines());
}
#[test]
fn reference_coherence_layout() {
    check!("coherence_layout.txt", layout_lines());
}
#[test]
fn reference_coherence_specs() {
    check!("coherence_specs.txt", specs_lines());
}
#[test]
fn reference_coherence_flow() {
    check!("coherence_flow.txt", flow_lines());
}
#[test]
fn reference_coherence_mouse() {
    check!("coherence_mouse.txt", mouse_lines());
}
#[test]
fn reference_coherence_misc() {
    check!("coherence_misc.txt", misc_lines());
}
#[test]
fn reference_app_groups() {
    check!("app_groups.txt", groups_lines());
}
#[test]
fn reference_proxy_planner() {
    check!("proxy_planner.txt", proxy_lines());
}
#[test]
fn reference_file_transfer() {
    check!("file_transfer.txt", transfer_lines());
}
#[test]
fn reference_capture() {
    check!("capture.txt", capture_lines());
}
