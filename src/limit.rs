//! CPU/memory limit on everything the queue runs, through systemd.
//!
//! When `pueued` is a systemd user service, every task it spawns lives in that
//! service's cgroup, so limiting the service limits tasks already running.
//! `set-property --runtime` writes two drop-in files that vanish on reboot.
//! Those files are also the record of "a limit is on": lifting it deletes them,
//! which brings back whatever the service itself configures, with nothing for
//! pueui to remember across restarts.

use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};

const GIB: u64 = 1 << 30;
const DROPINS: [&str; 2] = ["50-CPUQuota.conf", "50-MemoryHigh.conf"];

/// CPU (percent of one thread) and memory (bytes) caps; None = uncapped.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Limits {
    pub cpu_percent: Option<u64>,
    pub mem_bytes: Option<u64>,
}

impl Limits {
    /// Compact form for the header and toasts, e.g. `8 cpu · 16G`.
    pub fn label(&self) -> String {
        let cpu = self.cpu_percent.map(|p| {
            if p % 100 == 0 {
                format!("{} cpu", p / 100)
            } else {
                format!("{:.1} cpu", p as f64 / 100.0)
            }
        });
        let mem = self.mem_bytes.map(|b| {
            if b >= GIB {
                format!("{:.0}G", b as f64 / GIB as f64)
            } else {
                format!("{}M", b >> 20)
            }
        });
        [cpu, mem]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" · ")
    }

    /// The limit used until one is chosen: a quarter of the machine.
    pub fn default_for(threads: u64, mem_total: u64) -> Limits {
        // Whole gigabytes, and at least 2: below that a Rust link step mostly
        // thrashes.
        let gigs = ((mem_total / 4 + GIB / 2) / GIB).max(2);
        Limits {
            cpu_percent: Some((threads / 4).max(1) * 100),
            mem_bytes: Some(gigs * GIB),
        }
    }

    /// Parse the saved amounts: `<threads> <memory>`, e.g. `8 16G`,
    /// where either can be `off`.
    pub fn parse(text: &str) -> Result<Limits> {
        let mut words = text.split_whitespace();
        let (Some(cpus), Some(mem), None) = (words.next(), words.next(), words.next()) else {
            bail!("expected threads and memory, like 8 16G");
        };
        let cpu_percent = match cpus {
            "off" => None,
            s => match s.parse::<f64>() {
                Ok(n) if (0.01..=100_000.0).contains(&n) => Some((n * 100.0).round() as u64),
                _ => bail!("'{s}' is not a number of threads (or off)"),
            },
        };
        let mem_bytes = match mem {
            "off" => None,
            s => Some(
                parse_size(s)
                    .with_context(|| format!("'{s}' is not a size like 16G or 512M (or off)"))?,
            ),
        };
        if cpu_percent.is_none() && mem_bytes.is_none() {
            bail!("both off leaves nothing to limit");
        }
        Ok(Limits {
            cpu_percent,
            mem_bytes,
        })
    }

    /// The text [`Limits::parse`] reads back to the same value.
    pub fn spec(&self) -> String {
        let cpu = self
            .cpu_percent
            .map_or("off".into(), |p| (p as f64 / 100.0).to_string());
        let mem = self.mem_bytes.map_or("off".into(), |b| {
            if b % GIB == 0 {
                format!("{}G", b / GIB)
            } else {
                format!("{}M", b >> 20)
            }
        });
        format!("{cpu} {mem}")
    }

    /// The stricter of the two per resource, so turning the limit on can never
    /// loosen one the service already has.
    pub fn tighten(self, base: Limits) -> Limits {
        let min = |a: Option<u64>, b: Option<u64>| a.map(|a| b.map_or(a, |b| a.min(b)));
        Limits {
            cpu_percent: min(self.cpu_percent, base.cpu_percent),
            mem_bytes: min(self.mem_bytes, base.mem_bytes),
        }
    }
}

/// `16G` / `512M`, case-insensitive. A bare number is rejected: 16 bytes is
/// never what was meant, and would stall every task.
fn parse_size(s: &str) -> Option<u64> {
    let (num, unit) = s.split_at_checked(s.len().checked_sub(1)?)?;
    let shift = match unit {
        "G" | "g" => 30,
        "M" | "m" => 20,
        _ => return None,
    };
    let n: u64 = num.parse().ok().filter(|&n| n > 0)?;
    n.checked_mul(1 << shift)
}

/// The systemd user service `pueued` runs in.
#[derive(Debug)]
pub struct Service {
    pub unit: String,
    pub pid: u32,
    /// Its cgroup directory, where the limits in force can be read.
    pub cgroup: PathBuf,
    /// Where `set-property --runtime` keeps this unit's drop-ins.
    pub dropins: PathBuf,
}

impl Service {
    /// Find pueued by process rather than by assuming a unit name.
    pub fn find(proc_root: &Path, cgroup_root: &Path, runtime_dir: &Path) -> Result<Service> {
        let uid = std::fs::metadata("/proc/self")?.uid();
        let mut problem = "no running pueued found";
        for entry in std::fs::read_dir(proc_root)?.flatten() {
            let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse().ok()) else {
                continue;
            };
            let dir = entry.path();
            let is_pueued =
                std::fs::read_to_string(dir.join("comm")).is_ok_and(|c| c.trim() == "pueued");
            if !is_pueued || !entry.metadata().is_ok_and(|m| m.uid() == uid) {
                continue;
            }
            let cgroups = std::fs::read_to_string(dir.join("cgroup")).unwrap_or_default();
            let Some(path) = cgroups.lines().find_map(|l| l.strip_prefix("0::/")) else {
                problem = "limits need cgroup v2";
                continue;
            };
            let unit = path.rsplit('/').next().unwrap_or_default();
            if !path.contains("/user@") || !unit.ends_with(".service") {
                problem = "pueued is not a systemd user service, so it can't be limited";
                continue;
            }
            return Ok(Service {
                unit: unit.to_string(),
                pid,
                cgroup: cgroup_root.join(path),
                dropins: runtime_dir
                    .join("systemd/user.control")
                    .join(format!("{unit}.d")),
            });
        }
        bail!(problem)
    }

    fn find_live() -> Result<Service> {
        let runtime = match std::env::var_os("XDG_RUNTIME_DIR") {
            Some(dir) => PathBuf::from(dir),
            None => PathBuf::from(format!(
                "/run/user/{}",
                std::fs::metadata("/proc/self")?.uid()
            )),
        };
        Self::find(Path::new("/proc"), Path::new("/sys/fs/cgroup"), &runtime)
    }

    /// The caps in force right now, whoever set them.
    pub fn in_force(&self) -> Limits {
        let read = |file: &str| std::fs::read_to_string(self.cgroup.join(file)).ok();
        // "<quota> <period>" in microseconds; a quota of "max" is uncapped.
        let cpu_percent = read("cpu.max").and_then(|s| {
            let (quota, period) = s.trim().split_once(' ')?;
            let (quota, period): (u64, u64) = (quota.parse().ok()?, period.parse().ok()?);
            (quota * 100).checked_div(period)
        });
        Limits {
            cpu_percent,
            mem_bytes: read("memory.high").and_then(|s| s.trim().parse().ok()),
        }
    }

    /// The limit in force if a runtime one is on, else None.
    pub fn active(&self) -> Option<Limits> {
        DROPINS
            .iter()
            .any(|f| self.dropins.join(f).exists())
            .then(|| self.in_force())
    }

    pub fn apply(&self, limits: Limits) -> Result<()> {
        // A pueued started by hand from inside some other service shares that
        // service's cgroup; limiting it would throttle the unrelated service.
        let main = systemctl(&["show", &self.unit, "-p", "MainPID", "--value"])?;
        if main.trim() != self.pid.to_string() {
            bail!("pueued runs inside {}, not as its own service", self.unit);
        }
        let props: Vec<String> = [
            limits.cpu_percent.map(|p| format!("CPUQuota={p}%")),
            limits.mem_bytes.map(|b| format!("MemoryHigh={b}")),
        ]
        .into_iter()
        .flatten()
        .collect();
        let mut args = vec!["set-property", "--runtime", &self.unit];
        args.extend(props.iter().map(String::as_str));
        systemctl(&args).map(drop)
    }

    /// Put `limits` in force in place of any runtime limit already on, and
    /// return what was applied. The old one is lifted first: otherwise it
    /// would count as the service's own and could only ever be tightened.
    pub fn replace(&self, limits: Limits) -> Result<Limits> {
        if self.active().is_some() {
            self.lift()?;
        }
        let limits = limits.tighten(self.in_force());
        self.apply(limits)?;
        Ok(limits)
    }

    /// Drop the runtime limit, back to what the service itself configures.
    pub fn lift(&self) -> Result<()> {
        for file in DROPINS {
            let path = self.dropins.join(file);
            if path.exists() {
                std::fs::remove_file(&path)
                    .with_context(|| format!("could not remove {}", path.display()))?;
            }
        }
        // Tidy up systemd's directory too; it stays if anything else is in it.
        let _ = std::fs::remove_dir(&self.dropins);
        // Without the reload the removed limits would stay in force.
        systemctl(&["daemon-reload"]).map(drop)
    }
}

fn systemctl(args: &[&str]) -> Result<String> {
    let out = Command::new("systemctl")
        .arg("--user")
        .args(args)
        .output()
        .context("failed to spawn systemctl")?;
    if !out.status.success() {
        bail!(
            "systemctl {}: {}",
            args[0],
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The active limit for the header. Only reads files, so it is cheap enough
/// for every refresh.
pub fn status() -> Option<Limits> {
    Service::find_live().ok()?.active()
}

/// Where the chosen amounts are remembered between runs.
fn saved_path() -> Result<PathBuf> {
    let base = match std::env::var_os("XDG_STATE_HOME").filter(|d| !d.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => {
            PathBuf::from(std::env::var_os("HOME").context("HOME is not set")?).join(".local/state")
        }
    };
    Ok(base.join("pueui/limit"))
}

/// The amounts saved at `path`. None if there are none or they make no sense:
/// the panel then starts from the default, and applying it rewrites the file.
pub fn load(path: &Path) -> Option<Limits> {
    Limits::parse(&std::fs::read_to_string(path).ok()?).ok()
}

pub fn save(path: &Path, limits: Limits) -> Result<()> {
    path.parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| std::fs::write(path, limits.spec() + "\n"))
        .with_context(|| format!("could not save {}", path.display()))
}

/// The limit panel: one slider per resource, each running from the smallest
/// useful amount up to the whole machine, which means no limit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Panel {
    pub limits: Limits,
    /// The memory slider is the selected one, rather than CPU.
    pub on_memory: bool,
    pub threads: u64,
    /// Total RAM, in whole gigabytes.
    pub gigs: u64,
}

impl Panel {
    pub fn new(threads: u64, mem_total: u64, saved: Option<Limits>) -> Panel {
        Panel {
            limits: saved.unwrap_or_else(|| Limits::default_for(threads, mem_total)),
            on_memory: false,
            threads,
            gigs: (mem_total + GIB / 2) / GIB,
        }
    }

    pub fn reset(&mut self) {
        self.limits = Limits::default_for(self.threads, self.gigs * GIB);
    }

    /// Move the selected slider one thread or gigabyte.
    pub fn step(&mut self, up: bool) {
        let (value, unit, total) = if self.on_memory {
            (&mut self.limits.mem_bytes, GIB, self.gigs)
        } else {
            (&mut self.limits.cpu_percent, 100, self.threads)
        };
        // Saved amounts can sit between steps; land on the next whole one.
        let now = value.unwrap_or(total * unit);
        let next = if up {
            now / unit + 1
        } else {
            now.div_ceil(unit).saturating_sub(1).max(1)
        };
        // A one-thread machine has nothing below "no limit".
        *value = (next < total).then_some(next * unit);
    }

    /// Jump the selected slider to its smallest amount, or to no limit.
    pub fn jump(&mut self, max: bool) {
        let (value, unit, total) = if self.on_memory {
            (&mut self.limits.mem_bytes, GIB, self.gigs)
        } else {
            (&mut self.limits.cpu_percent, 100, self.threads)
        };
        *value = (!max && total > 1).then_some(unit);
    }
}

fn open() -> Result<Panel> {
    let threads = std::thread::available_parallelism()?.get() as u64;
    let meminfo = std::fs::read_to_string("/proc/meminfo")?;
    let mem_kib: u64 = meminfo
        .lines()
        .find_map(|l| l.strip_prefix("MemTotal:"))
        .and_then(|v| v.trim().trim_end_matches(" kB").parse().ok())
        .context("could not read total memory")?;
    // Say so now, not after the reader has picked amounts, if this pueued
    // cannot be limited.
    Service::find_live()?;
    Ok(Panel::new(threads, mem_kib * 1024, load(&saved_path()?)))
}

fn set(limits: Option<Limits>) -> Result<Option<Limits>> {
    let service = Service::find_live()?;
    let Some(limits) = limits else {
        if service.active().is_some() {
            service.lift()?;
        }
        return Ok(None);
    };
    save(&saved_path()?, limits)?;
    service.replace(limits).map(Some)
}

/// What the limit panel does. A value rather than direct calls, so a test
/// pressing the keys can never throttle the real queue on its machine.
#[derive(Clone, Copy)]
pub struct Limiter {
    pub open: fn() -> Result<Panel>,
    /// Remember and apply these amounts, or with None switch the limit off.
    /// Returns the limit now active.
    pub set: fn(Option<Limits>) -> Result<Option<Limits>>,
}

impl Limiter {
    pub const LIVE: Limiter = Limiter { open, set };
    pub const INERT: Limiter = Limiter {
        open: || bail!("not available"),
        set: |_| Ok(None),
    };
}
