//! État de la machine : processeur, mémoire, carte graphique, disque.
//!
//! Tout est lu dans `/proc` et `/sys`, comme le font `top` ou `nvtop`, sans
//! bibliothèque ni programme externe. La carte graphique est lue par le
//! pilote amdgpu (`/sys/class/drm/card*/device`) ; une autre carte est
//! simplement absente du relevé.

use std::fs;
use std::path::{Path, PathBuf};

/// Relevé de la carte graphique.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct GpuStats {
    /// Charge de calcul (%).
    pub busy_percent: Option<f32>,
    /// VRAM utilisée (octets).
    pub vram_used: Option<u64>,
    /// VRAM totale (octets).
    pub vram_total: Option<u64>,
    /// Température (°C).
    pub temperature: Option<f32>,
}

/// Relevé de la machine. Une valeur illisible vaut `None`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MachineStats {
    /// Charge du processeur depuis le relevé précédent (%), absente au
    /// premier relevé.
    pub cpu_percent: Option<f32>,
    /// Mémoire utilisée (octets).
    pub ram_used: Option<u64>,
    /// Mémoire totale (octets).
    pub ram_total: Option<u64>,
    /// Carte graphique, si un pilote amdgpu est trouvé.
    pub gpu: Option<GpuStats>,
    /// Espace occupé sur le disque des données (octets).
    pub disk_used: Option<u64>,
    /// Taille du disque des données (octets).
    pub disk_total: Option<u64>,
    /// Mémoire occupée par le programme qui fait le relevé (octets).
    pub self_rss: Option<u64>,
}

/// Fait des relevés successifs (la charge du processeur se calcule entre
/// deux relevés).
#[derive(Debug, Clone)]
pub struct MachineSampler {
    root: PathBuf,
    disk: PathBuf,
    last_cpu: Option<CpuTimes>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CpuTimes {
    busy: u64,
    total: u64,
}

impl MachineSampler {
    /// Relevés de cette machine ; `disk` est un dossier du disque à
    /// surveiller (celui de la base, en général).
    pub fn new(disk: impl Into<PathBuf>) -> Self {
        Self::with_root("/", disk)
    }

    /// Relevés lus sous `root` au lieu de `/` (pour les tests).
    pub fn with_root(root: impl Into<PathBuf>, disk: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            disk: disk.into(),
            last_cpu: None,
        }
    }

    /// Nouveau relevé.
    pub fn sample(&mut self) -> MachineStats {
        let cpu = read(&self.root.join("proc/stat")).and_then(|s| parse_cpu(&s));
        let cpu_percent = match (self.last_cpu, cpu) {
            (Some(a), Some(b)) if b.total > a.total => {
                Some(100.0 * (b.busy.saturating_sub(a.busy)) as f32 / (b.total - a.total) as f32)
            }
            _ => None,
        };
        if cpu.is_some() {
            self.last_cpu = cpu;
        }
        let (ram_total, ram_used) = read(&self.root.join("proc/meminfo"))
            .map(|s| parse_meminfo(&s))
            .unwrap_or_default();
        let (disk_total, disk_used) = disk_usage(&self.disk);
        MachineStats {
            cpu_percent,
            ram_used,
            ram_total,
            gpu: find_gpu(&self.root.join("sys/class/drm")),
            disk_used,
            disk_total,
            self_rss: read(&self.root.join("proc/self/status")).and_then(|s| parse_rss(&s)),
        }
    }
}

fn read(path: &Path) -> Option<String> {
    fs::read_to_string(path).ok()
}

fn read_number<T: std::str::FromStr>(path: &Path) -> Option<T> {
    read(path)?.trim().parse().ok()
}

/// Première ligne de `/proc/stat` : temps cumulés du processeur.
fn parse_cpu(stat: &str) -> Option<CpuTimes> {
    let line = stat.lines().find(|l| l.starts_with("cpu "))?;
    let v: Vec<u64> = line
        .split_whitespace()
        .skip(1)
        .filter_map(|n| n.parse().ok())
        .collect();
    if v.len() < 4 {
        return None;
    }
    // user nice system idle iowait irq softirq steal (guest est déjà compté
    // dans user).
    let total: u64 = v.iter().take(8).sum();
    let idle = v[3] + v.get(4).copied().unwrap_or(0);
    Some(CpuTimes {
        busy: total - idle,
        total,
    })
}

/// (totale, utilisée) depuis `/proc/meminfo`, en octets.
fn parse_meminfo(text: &str) -> (Option<u64>, Option<u64>) {
    let kib = |key: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(key)?.strip_prefix(':'))
            .and_then(|rest| rest.split_whitespace().next()?.parse::<u64>().ok())
            .map(|k| k * 1024)
    };
    let total = kib("MemTotal");
    let used = match (total, kib("MemAvailable")) {
        (Some(t), Some(a)) => Some(t.saturating_sub(a)),
        _ => None,
    };
    (total, used)
}

fn parse_rss(status: &str) -> Option<u64> {
    status
        .lines()
        .find_map(|l| l.strip_prefix("VmRSS:"))
        .and_then(|rest| rest.split_whitespace().next()?.parse::<u64>().ok())
        .map(|k| k * 1024)
}

/// Première carte amdgpu qui expose sa VRAM.
fn find_gpu(drm: &Path) -> Option<GpuStats> {
    let mut cards: Vec<PathBuf> = fs::read_dir(drm)
        .ok()?
        .filter_map(|e| e.ok())
        .filter(|e| {
            let name = e.file_name();
            let name = name.to_string_lossy();
            name.starts_with("card") && !name.contains('-')
        })
        .map(|e| e.path().join("device"))
        .filter(|d| d.join("mem_info_vram_total").exists())
        .collect();
    cards.sort();
    let dev = cards.into_iter().next()?;
    let temperature = fs::read_dir(dev.join("hwmon"))
        .ok()
        .and_then(|mut it| it.find_map(|e| read_number::<f32>(&e.ok()?.path().join("temp1_input"))))
        .map(|milli| milli / 1000.0);
    Some(GpuStats {
        busy_percent: read_number(&dev.join("gpu_busy_percent")),
        vram_used: read_number(&dev.join("mem_info_vram_used")),
        vram_total: read_number(&dev.join("mem_info_vram_total")),
        temperature,
    })
}

/// (taille, occupé) du disque qui contient `path`, en octets.
fn disk_usage(path: &Path) -> (Option<u64>, Option<u64>) {
    // Le dossier de la base n'existe peut-être pas encore : on remonte.
    let mut p = path;
    while !p.exists() {
        match p.parent() {
            Some(parent) => p = parent,
            None => return (None, None),
        }
    }
    match rustix::fs::statvfs(p) {
        Ok(s) => {
            let total = s.f_blocks * s.f_frsize;
            let free = s.f_bavail * s.f_frsize;
            (Some(total), Some(total.saturating_sub(free)))
        }
        Err(_) => (None, None),
    }
}

/// Octets en Go lisibles (« 9,4 Go »).
pub fn gigabytes(bytes: u64) -> String {
    format!("{:.1} Go", bytes as f64 / 1e9).replace('.', ",")
}

/// Octets en Mo lisibles (« 41 Mo »).
pub fn megabytes(bytes: u64) -> String {
    format!("{} Mo", (bytes as f64 / 1e6).round())
}

/// Vrai si le processus existe encore.
pub fn process_alive(pid: u32) -> bool {
    Path::new(&format!("/proc/{pid}")).exists()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, rel: &str, text: &str) {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    }

    #[test]
    fn reads_a_fake_amd_machine() {
        let root =
            std::env::temp_dir().join(format!("orchestratix-machine-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        write(
            &root,
            "proc/stat",
            "cpu  100 0 100 800 0 0 0 0 0 0\ncpu0 1 1 1 1\n",
        );
        write(
            &root,
            "proc/meminfo",
            "MemTotal:       32000000 kB\nMemFree:  100 kB\nMemAvailable:   22000000 kB\n",
        );
        write(&root, "proc/self/status", "Name: x\nVmRSS:\t   40960 kB\n");
        let dev = "sys/class/drm/card1/device";
        write(&root, &format!("{dev}/gpu_busy_percent"), "97\n");
        write(&root, &format!("{dev}/mem_info_vram_used"), "6100000000\n");
        write(&root, &format!("{dev}/mem_info_vram_total"), "8000000000\n");
        write(&root, &format!("{dev}/hwmon/hwmon3/temp1_input"), "71000\n");
        // Une sortie d'écran (card1-DP-1) n'est pas une carte.
        write(&root, "sys/class/drm/card1-DP-1/status", "connected\n");

        let mut s = MachineSampler::with_root(&root, &root);
        let first = s.sample();
        assert_eq!(first.cpu_percent, None);
        assert_eq!(first.ram_total, Some(32_000_000 * 1024));
        assert_eq!(first.ram_used, Some(10_000_000 * 1024));
        assert_eq!(first.self_rss, Some(40960 * 1024));
        assert!(first.disk_total.is_some());
        let gpu = first.gpu.unwrap();
        assert_eq!(gpu.busy_percent, Some(97.0));
        assert_eq!(gpu.vram_used, Some(6_100_000_000));
        assert_eq!(gpu.vram_total, Some(8_000_000_000));
        assert_eq!(gpu.temperature, Some(71.0));

        // 100 de travail sur 200 de plus : 50 %.
        write(&root, "proc/stat", "cpu  150 0 150 900 0 0 0 0 0 0\n");
        assert_eq!(s.sample().cpu_percent, Some(50.0));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn no_gpu_no_crash() {
        let root = std::env::temp_dir().join(format!("orchestratix-vide-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let st = MachineSampler::with_root(&root, root.join("absent/dossier")).sample();
        assert_eq!(st.gpu, None);
        assert_eq!(st.cpu_percent, None);
        assert!(st.disk_total.is_some());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn readable_gigabytes() {
        assert_eq!(gigabytes(9_400_000_000), "9,4 Go");
        assert_eq!(megabytes(41_200_000), "41 Mo");
    }
}
