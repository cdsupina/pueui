//! The CPU/memory limit toggle.

use std::path::PathBuf;
use std::process::Command;

use pueui::app::{App, Modal};
use pueui::limit::{Limits, Panel, Service, load, save};
use pueui::pueue::State;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

const GIB: u64 = 1 << 30;
const LIMITS: Limits = Limits {
    cpu_percent: Some(800),
    mem_bytes: Some(16 * GIB),
};

fn app() -> App {
    let state: State = serde_json::from_str(include_str!("fixtures/status.json")).unwrap();
    App::with_state(state)
}

fn press(app: &mut App, code: KeyCode) -> String {
    app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
    let mut terminal = Terminal::new(TestBackend::new(110, 30)).unwrap();
    terminal
        .draw(|f| {
            pueui::ui::draw(f, app);
        })
        .unwrap();
    terminal.backend().to_string()
}

/// A scratch directory standing in for /proc, the cgroup tree and the runtime
/// directory; removed on drop.
struct Fake(PathBuf);

impl Fake {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("pueui-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Fake(dir)
    }

    fn write(&self, path: &str, text: &str) {
        let path = self.0.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn process(&self, pid: u32, comm: &str, cgroup: &str) {
        self.write(&format!("proc/{pid}/comm"), &format!("{comm}\n"));
        self.write(&format!("proc/{pid}/cgroup"), &format!("0::{cgroup}\n"));
    }

    fn find(&self) -> anyhow::Result<Service> {
        std::fs::create_dir_all(self.0.join("proc")).unwrap();
        Service::find(
            &self.0.join("proc"),
            &self.0.join("cgroup"),
            &self.0.join("run"),
        )
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// An app whose limit panel works on made-up state.
fn limitable() -> App {
    let mut app = app();
    app.limiter.open = || Ok(Panel::new(32, 64 * GIB, None));
    app.limiter.set = Ok;
    app
}

#[test]
fn the_panel_turns_the_limit_on_changes_it_and_turns_it_off() {
    let mut app = limitable();
    let screen = press(&mut app, KeyCode::Char('L'));
    assert!(screen.contains("now: off"), "{screen}");
    assert!(screen.contains("8 of 32 threads"), "{screen}");
    assert!(screen.contains("16G of 64G"), "{screen}");
    assert!(
        screen.contains(&format!("▸ CPU     {}░", "█".repeat(6))),
        "{screen}"
    );
    assert_eq!(app.limit, None, "opening changes nothing");

    let screen = press(&mut app, KeyCode::Enter);
    let header = screen.lines().next().unwrap();
    assert!(header.contains("limit 8 cpu · 16G"), "{screen}");
    assert!(screen.contains("whole queue limited"), "{screen}");
    assert!(matches!(app.modal, Modal::None));

    for code in [KeyCode::Char('L'), KeyCode::Left, KeyCode::Down] {
        press(&mut app, code);
    }
    let screen = press(&mut app, KeyCode::Right);
    assert!(screen.contains("now: limited to 8 cpu · 16G"), "{screen}");
    let screen = press(&mut app, KeyCode::Enter);
    let header = screen.lines().next().unwrap();
    assert!(header.contains("limit 7 cpu · 17G"), "{screen}");

    press(&mut app, KeyCode::Char('L'));
    let screen = press(&mut app, KeyCode::Char('o'));
    assert!(!screen.lines().next().unwrap().contains("limit"));
    assert!(screen.contains("queue limit off"), "{screen}");
}

/// One key, no panel: on with the last amounts used, and off again.
#[test]
fn the_quick_key_switches_the_last_amounts_on_and_off() {
    let mut app = limitable();
    app.limiter.open = || Ok(Panel::new(32, 64 * GIB, Some(Limits::parse("6 12G")?)));
    let screen = press(&mut app, KeyCode::Char('l'));
    assert!(matches!(app.modal, Modal::None));
    let header = screen.lines().next().unwrap();
    assert!(header.contains("limit 6 cpu · 12G"), "{screen}");

    let screen = press(&mut app, KeyCode::Char('l'));
    assert_eq!(app.limit, None);
    assert!(screen.contains("queue limit off"), "{screen}");

    app.limiter.open = || anyhow::bail!("no running pueued found");
    let screen = press(&mut app, KeyCode::Char('l'));
    assert!(screen.contains("no running pueued found"), "{screen}");
    assert_eq!(app.limit, None);
}

/// Esc leaves the limit alone, and both sliders at the top means off.
#[test]
fn cancelling_and_no_limit() {
    let mut app = limitable();
    app.limit = Some(LIMITS);
    for code in [KeyCode::Char('L'), KeyCode::Left, KeyCode::Esc] {
        press(&mut app, code);
    }
    assert!(matches!(app.modal, Modal::None));
    assert_eq!(app.limit, Some(LIMITS));

    for code in [KeyCode::Char('L'), KeyCode::End, KeyCode::Tab] {
        press(&mut app, code);
    }
    let screen = press(&mut app, KeyCode::End);
    assert_eq!(screen.matches("no limit").count(), 2, "{screen}");
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.limit, None);
}

/// A failure says why, and leaves both the panel and the shown limit alone.
#[test]
fn a_failure_is_reported() {
    let mut app = limitable();
    app.limit = Some(LIMITS);
    app.limiter.set = |_| anyhow::bail!("systemctl went wrong");
    press(&mut app, KeyCode::Char('L'));
    let screen = press(&mut app, KeyCode::Enter);
    assert!(screen.contains("systemctl went wrong"), "{screen}");
    assert!(matches!(app.modal, Modal::Limit(_)));
    assert_eq!(app.limit, Some(LIMITS));

    app.modal = Modal::None;
    app.limiter.open = || anyhow::bail!("no running pueued found");
    let screen = press(&mut app, KeyCode::Char('L'));
    assert!(screen.contains("no running pueued found"), "{screen}");
    assert!(matches!(app.modal, Modal::None));
}

#[test]
fn sliders_stop_at_both_ends() {
    let mut p = Panel::new(4, 8 * GIB, None);
    assert_eq!(p.limits.spec(), "1 2G");
    p.step(false);
    assert_eq!(p.limits.spec(), "1 2G", "never below one thread");
    for _ in 0..9 {
        p.step(true);
    }
    assert_eq!(p.limits.cpu_percent, None, "the top is no limit");
    p.step(false);
    assert_eq!(p.limits.cpu_percent, Some(300));

    p.on_memory = true;
    p.jump(false);
    assert_eq!(p.limits.mem_bytes, Some(GIB));
    p.jump(true);
    assert_eq!(p.limits.mem_bytes, None);
    p.reset();
    assert_eq!(p.limits.spec(), "1 2G");

    // Hand-edited amounts land on the nearest whole step.
    let mut p = Panel::new(4, 8 * GIB, Some(Limits::parse("1.5 512M").unwrap()));
    p.step(true);
    assert_eq!(p.limits.cpu_percent, Some(200));
    p.limits.cpu_percent = Some(150);
    p.step(false);
    assert_eq!(p.limits.cpu_percent, Some(100));

    let mut single = Panel::new(1, 8 * GIB, None);
    for up in [true, false] {
        single.step(up);
        assert_eq!(single.limits.cpu_percent, None);
    }
}

#[test]
fn the_panel_fits_any_terminal() {
    for w in 1..100 {
        for h in 1..14 {
            let mut app = limitable();
            app.on_key(KeyEvent::new(KeyCode::Char('L'), KeyModifiers::NONE));
            let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
            terminal
                .draw(|f| {
                    pueui::ui::draw(f, &app);
                })
                .unwrap();
        }
    }
}

/// The help window shows the whole text, first line to last.
#[test]
fn help_is_not_cut_off() {
    let mut app = app();
    app.on_key(KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE));
    let mut terminal = Terminal::new(TestBackend::new(100, 40)).unwrap();
    terminal
        .draw(|f| {
            pueui::ui::draw(f, &app);
        })
        .unwrap();
    let screen = terminal.backend().to_string();
    for line in pueui::app::HELP_TEXT.lines() {
        assert!(screen.contains(line.trim_end()), "missing: {line}");
    }
}

#[test]
fn default_is_a_quarter_with_floors() {
    assert_eq!(Limits::default_for(32, 64 * GIB), LIMITS);
    // Real machines report a bit less than their nominal RAM.
    assert_eq!(Limits::default_for(32, 62 * GIB + 700).spec(), "8 16G");
    assert_eq!(Limits::default_for(2, 4 * GIB).spec(), "1 2G");
}

#[test]
fn amounts_are_parsed_and_bad_ones_rejected() {
    let set = Limits::parse(" 1.5  512m ").unwrap();
    assert_eq!(set.cpu_percent, Some(150));
    assert_eq!(set.mem_bytes, Some(512 << 20));
    assert_eq!(set.label(), "1.5 cpu · 512M");
    assert_eq!(Limits::parse("8 off").unwrap().label(), "8 cpu");

    for text in ["8 16G", "1.5 512M", "0.07 off", "off 3G"] {
        assert_eq!(Limits::parse(text).unwrap().spec(), text, "round trip");
    }
    for bad in [
        "",
        "8",
        "8 16G 2",
        "0 1G",
        "-1 1G",
        "nan 1G",
        "inf 1G",
        "lots 1G",
        "8 0G",
        "8 16",
        "8 G",
        "8 -1G",
        "8 16é",
        "8 99999999999G",
        "off off",
    ] {
        assert!(Limits::parse(bad).is_err(), "{bad:?}");
    }
}

#[test]
fn amounts_are_remembered() {
    let fake = Fake::new("save");
    let path = fake.0.join("state/pueui/limit");
    assert_eq!(load(&path), None);
    save(&path, LIMITS).unwrap();
    assert_eq!(load(&path), Some(LIMITS));
    fake.write("state/pueui/limit", "garbage");
    assert_eq!(load(&path), None, "falls back to the default");
}

#[test]
fn a_stricter_existing_limit_is_kept() {
    let base = Limits {
        cpu_percent: None,
        mem_bytes: Some(4 * GIB),
    };
    let got = LIMITS.tighten(base);
    assert_eq!(got.cpu_percent, Some(800));
    assert_eq!(got.mem_bytes, Some(4 * GIB));
}

#[test]
fn finds_the_service_under_any_name_and_reads_its_limit() {
    let fake = Fake::new("find");
    let cg = "/user.slice/user-1000.slice/user@1000.service/app.slice/my-queue.service";
    fake.process(10, "zsh", "/user.slice/other.scope");
    fake.process(20, "pueued", cg);
    fake.write(&format!("cgroup{cg}/cpu.max"), "max 100000\n");
    fake.write(&format!("cgroup{cg}/memory.high"), "max\n");
    let service = fake.find().unwrap();
    assert_eq!(
        (service.unit.as_str(), service.pid),
        ("my-queue.service", 20)
    );
    assert_eq!(service.in_force(), Limits::default());
    assert_eq!(service.active(), None);

    // Caps alone are the service's own configuration; the drop-in is what
    // marks a runtime limit.
    fake.write(&format!("cgroup{cg}/cpu.max"), "800000 100000\n");
    fake.write(&format!("cgroup{cg}/memory.high"), "17179869184\n");
    assert_eq!(service.active(), None);
    let dropin = "run/systemd/user.control/my-queue.service.d/50-CPUQuota.conf";
    fake.write(dropin, "[Service]\nCPUQuota=800%\n");
    assert_eq!(service.active(), Some(LIMITS));
}

#[test]
fn unsupported_setups_get_a_reason() {
    let none = Fake::new("none");
    assert!(none.find().unwrap_err().to_string().contains("no running"));

    for (name, cgroup) in [
        ("system", "/system.slice/pueued.service"),
        (
            "terminal",
            "/user.slice/user-1000.slice/user@1000.service/app.slice/term.scope",
        ),
    ] {
        let fake = Fake::new(name);
        fake.process(20, "pueued", cgroup);
        let err = fake.find().unwrap_err().to_string();
        assert!(err.contains("not a systemd user service"), "{err}");
    }
}

/// Apply and lift for real, on a throwaway service rather than pueued:
/// `cargo test --test limit -- --ignored`
#[test]
#[ignore = "needs a systemd user session"]
fn live_apply_and_lift_restores_the_services_own_limit() {
    let sc = |args: &[&str]| {
        let out = Command::new("systemctl")
            .arg("--user")
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    };
    struct Unit(PathBuf, String);
    impl Drop for Unit {
        fn drop(&mut self) {
            let run = |args: &[&str]| Command::new("systemctl").arg("--user").args(args).status();
            let _ = run(&["stop", &self.1]);
            let _ = std::fs::remove_file(&self.0);
            let _ = run(&["daemon-reload"]);
        }
    }
    let runtime = PathBuf::from(std::env::var("XDG_RUNTIME_DIR").unwrap());
    let name = format!("pueui-test-{}.service", std::process::id());
    let file = runtime.join("systemd/user").join(&name);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let unit = Unit(file, name);
    let sleep = "[Service]\nExecStart=/usr/bin/env sleep 60\nMemoryHigh=4G\n";
    std::fs::write(&unit.0, sleep).unwrap();
    sc(&["daemon-reload"]);
    sc(&["start", &unit.1]);

    let cgroup = sc(&["show", &unit.1, "-p", "ControlGroup", "--value"]);
    let pid = sc(&["show", &unit.1, "-p", "MainPID", "--value"]);
    let mut service = Service {
        unit: unit.1.clone(),
        pid: pid.parse().unwrap(),
        cgroup: PathBuf::from(format!("/sys/fs/cgroup{cgroup}")),
        dropins: runtime.join(format!("systemd/user.control/{}.d", unit.1)),
    };
    let own = service.in_force();
    assert_eq!(own.mem_bytes, Some(4 * GIB));

    let limit = Limits {
        cpu_percent: Some(150),
        mem_bytes: Some(GIB),
    };
    service.apply(limit).unwrap();
    assert_eq!(service.active(), Some(limit));
    // A looser limit can replace a tighter one, but not the service's own.
    let looser = Limits {
        cpu_percent: Some(300),
        mem_bytes: Some(8 * GIB),
    };
    let got = service.replace(looser).unwrap();
    assert_eq!(got.cpu_percent, Some(300));
    assert_eq!(got.mem_bytes, Some(4 * GIB));
    assert_eq!(service.active(), Some(got));
    // Dropping one resource clears its old cap.
    let cpu_only = Limits {
        mem_bytes: None,
        ..looser
    };
    service.replace(cpu_only).unwrap();
    assert_eq!(service.in_force().mem_bytes, own.mem_bytes);
    service.lift().unwrap();
    assert_eq!(service.active(), None);
    assert_eq!(service.in_force(), own, "the service's own cap is back");
    assert!(!service.dropins.exists(), "nothing left behind");

    // Not the unit's main process: refuse rather than throttle a stranger.
    service.pid += 1;
    assert!(service.apply(limit).is_err());
    assert_eq!(service.active(), None);
}
