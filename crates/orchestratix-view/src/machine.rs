//! État de la machine : processeur, mémoire, carte graphique, disque.
//!
//! Tout est lu dans `/proc` et `/sys`, comme le font `top` ou `nvtop`, sans
//! bibliothèque ni programme externe. La carte graphique est lue par le
//! pilote amdgpu (`/sys/class/drm/card*/device`) ; une autre carte est
//! simplement absente du relevé.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

/// Consommation du processeur au repos, quand elle n'est pas mesurée (W).
pub const CPU_IDLE_WATTS: f32 = 10.0;
/// Consommation du processeur à pleine charge, quand elle n'est pas mesurée
/// (W ; TDP courant d'un processeur de bureau à 6 cœurs).
pub const CPU_MAX_WATTS: f32 = 65.0;
/// Forfait pour le reste du PC : carte mère, mémoire, disque, ventilateurs (W).
pub const REST_WATTS: f32 = 30.0;

/// Puissance électrique de la machine, en partie mesurée, en partie estimée.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Power {
    /// Total estimé (W).
    pub total_watts: f32,
    /// Carte graphique, mesurée par le pilote (W).
    pub gpu_watts: Option<f32>,
    /// Processeur (W).
    pub cpu_watts: f32,
    /// Vrai si le processeur est mesuré (compteur RAPL lisible), faux s'il
    /// est estimé d'après sa charge.
    pub cpu_measured: bool,
}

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
    /// Puissance consommée (W).
    pub watts: Option<f32>,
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
    /// Puissance électrique, absente au premier relevé si le processeur
    /// n'est pas mesuré.
    pub power: Option<Power>,
}

/// Fait des relevés successifs (la charge du processeur se calcule entre
/// deux relevés).
#[derive(Debug, Clone)]
pub struct MachineSampler {
    root: PathBuf,
    disk: PathBuf,
    last_cpu: Option<CpuTimes>,
    last_rapl: Option<(u64, Instant)>,
    last_power: Option<(f32, Instant)>,
    energy_wh: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CpuTimes {
    busy: u64,
    total: u64,
}

impl MachineStats {
    /// Une ligne : « CPU 12 % · RAM 9,1 / 31,3 Go · GPU 98 % · VRAM 7,2 / 8,0 Go
    /// · 71 °C · disque 120,4 / 238,5 Go ». Une valeur illisible vaut « ? ».
    pub fn summary(&self) -> String {
        let pair = |u: Option<u64>, tot: Option<u64>| match (u, tot) {
            (Some(u), Some(t)) => format!(
                "{} / {}",
                gigabytes(u).trim_end_matches(" Go"),
                gigabytes(t)
            ),
            _ => "?".into(),
        };
        let pct = |p: Option<f32>| p.map(|p| format!("{p:.0} %")).unwrap_or_else(|| "?".into());
        let mut line = format!(
            "CPU {} · RAM {}",
            pct(self.cpu_percent),
            pair(self.ram_used, self.ram_total)
        );
        if let Some(g) = &self.gpu {
            let temp = g
                .temperature
                .map(|c| format!(" · {c:.0} °C"))
                .unwrap_or_default();
            line.push_str(&format!(
                " · GPU {} · VRAM {}{temp}",
                pct(g.busy_percent),
                pair(g.vram_used, g.vram_total)
            ));
        }
        line.push_str(&format!(
            " · disque {}",
            pair(self.disk_used, self.disk_total)
        ));
        line
    }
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
            last_rapl: None,
            last_power: None,
            energy_wh: 0.0,
        }
    }

    /// Énergie consommée depuis le dernier appel (Wh, d'après les relevés),
    /// remise à zéro.
    pub fn take_energy_wh(&mut self) -> f64 {
        std::mem::take(&mut self.energy_wh)
    }

    /// Nouveau relevé.
    pub fn sample(&mut self) -> MachineStats {
        self.sample_at(Instant::now())
    }

    fn sample_at(&mut self, now: Instant) -> MachineStats {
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
        let gpu = find_gpu(&self.root.join("sys/class/drm"));

        // Processeur : compteur d'énergie RAPL s'il est lisible (souvent
        // réservé à root), sinon estimation d'après la charge.
        let rapl = read_number::<u64>(&self.root.join("sys/class/powercap/intel-rapl:0/energy_uj"));
        let measured = match (self.last_rapl, rapl) {
            (Some((a, t)), Some(b)) if b >= a => {
                let secs = now.duration_since(t).as_secs_f32();
                (secs > 0.0).then(|| (b - a) as f32 / 1e6 / secs)
            }
            _ => None,
        };
        self.last_rapl = rapl.map(|e| (e, now));
        let cpu = match (measured, cpu_percent) {
            (Some(w), _) => Some((w, true)),
            (None, Some(p)) => Some((
                CPU_IDLE_WATTS + (CPU_MAX_WATTS - CPU_IDLE_WATTS) * p / 100.0,
                false,
            )),
            (None, None) => None,
        };
        let power = cpu.map(|(cpu_watts, cpu_measured)| {
            let gpu_watts = gpu.as_ref().and_then(|g| g.watts);
            Power {
                total_watts: cpu_watts + gpu_watts.unwrap_or(0.0) + REST_WATTS,
                gpu_watts,
                cpu_watts,
                cpu_measured,
            }
        });
        // Énergie : puissance moyenne entre deux relevés × durée.
        if let Some(p) = power {
            if let Some((before, t)) = self.last_power {
                let hours = now.duration_since(t).as_secs_f64() / 3600.0;
                self.energy_wh += f64::from(before + p.total_watts) / 2.0 * hours;
            }
            self.last_power = Some((p.total_watts, now));
        }
        MachineStats {
            cpu_percent,
            ram_used,
            ram_total,
            gpu,
            disk_used,
            disk_total,
            self_rss: read(&self.root.join("proc/self/status")).and_then(|s| parse_rss(&s)),
            power,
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
    let hwmon: Vec<PathBuf> = fs::read_dir(dev.join("hwmon"))
        .map(|it| it.filter_map(|e| Some(e.ok()?.path())).collect())
        .unwrap_or_default();
    let from_hwmon = |file: &str| hwmon.iter().find_map(|h| read_number::<f32>(&h.join(file)));
    let temperature = from_hwmon("temp1_input").map(|milli| milli / 1000.0);
    // Selon la carte, le pilote donne la moyenne ou l'instantané (µW).
    let watts = from_hwmon("power1_average")
        .or_else(|| from_hwmon("power1_input"))
        .map(|micro| micro / 1e6);
    Some(GpuStats {
        busy_percent: read_number(&dev.join("gpu_busy_percent")),
        vram_used: read_number(&dev.join("mem_info_vram_used")),
        vram_total: read_number(&dev.join("mem_info_vram_total")),
        temperature,
        watts,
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

impl Power {
    /// « ≈ 187 W (GPU 120 W mesuré, CPU 38 W estimé, reste du PC 30 W
    /// estimé) ».
    pub fn summary(&self) -> String {
        let gpu = self
            .gpu_watts
            .map(|w| format!("GPU {w:.0} W mesuré, "))
            .unwrap_or_else(|| "GPU non mesuré, ".into());
        let cpu = if self.cpu_measured {
            "mesuré"
        } else {
            "estimé"
        };
        format!(
            "≈ {:.0} W ({gpu}CPU {:.0} W {cpu}, reste du PC {REST_WATTS:.0} W estimé)",
            self.total_watts, self.cpu_watts
        )
    }
}

/// Énergie lisible : « 85 Wh » ou « 3,42 kWh ».
pub fn energy_label(wh: f64) -> String {
    if wh < 1000.0 {
        format!("{wh:.0} Wh")
    } else {
        format!("{:.2} kWh", wh / 1000.0).replace('.', ",")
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
    use std::time::Duration;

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
        write(
            &root,
            &format!("{dev}/hwmon/hwmon3/power1_average"),
            "120000000\n",
        );
        // Une sortie d'écran (card1-DP-1) n'est pas une carte.
        write(&root, "sys/class/drm/card1-DP-1/status", "connected\n");

        let mut s = MachineSampler::with_root(&root, &root);
        let t0 = Instant::now();
        let first = s.sample_at(t0);
        assert_eq!(first.cpu_percent, None);
        // Ni RAPL ni charge connue : pas encore de puissance.
        assert_eq!(first.power, None);
        assert_eq!(first.ram_total, Some(32_000_000 * 1024));
        assert_eq!(first.ram_used, Some(10_000_000 * 1024));
        assert_eq!(first.self_rss, Some(40960 * 1024));
        assert!(first.disk_total.is_some());
        let gpu = first.gpu.unwrap();
        assert_eq!(gpu.busy_percent, Some(97.0));
        assert_eq!(gpu.vram_used, Some(6_100_000_000));
        assert_eq!(gpu.vram_total, Some(8_000_000_000));
        assert_eq!(gpu.temperature, Some(71.0));
        assert_eq!(gpu.watts, Some(120.0));

        // 100 de travail sur 200 de plus : 50 %, donc processeur estimé à
        // mi-chemin entre repos et pleine charge.
        write(&root, "proc/stat", "cpu  150 0 150 900 0 0 0 0 0 0\n");
        let second = s.sample_at(t0 + Duration::from_secs(1));
        assert_eq!(second.cpu_percent, Some(50.0));
        let p = second.power.unwrap();
        assert!(!p.cpu_measured);
        assert_eq!(p.cpu_watts, 37.5);
        assert_eq!(p.total_watts, 37.5 + 120.0 + REST_WATTS);

        // Compteur RAPL lisible : 30 J en 1 s, soit 30 W.
        write(
            &root,
            "sys/class/powercap/intel-rapl:0/energy_uj",
            "1000000\n",
        );
        s.sample_at(t0 + Duration::from_secs(3600));
        write(
            &root,
            "sys/class/powercap/intel-rapl:0/energy_uj",
            "31000000\n",
        );
        let p = s.sample_at(t0 + Duration::from_secs(3601)).power.unwrap();
        assert!(p.cpu_measured);
        assert_eq!(p.cpu_watts, 30.0);
        // Environ une heure entre le 2e et le 3e relevé, à 187,5 W puis
        // 160 W (processeur au repos : /proc/stat n'a pas bougé).
        let wh = s.take_energy_wh();
        assert!(wh > 150.0 && wh < 190.0, "{wh}");
        assert_eq!(s.take_energy_wh(), 0.0);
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
        assert_eq!(energy_label(85.4), "85 Wh");
        assert_eq!(energy_label(3420.0), "3,42 kWh");
    }
}
