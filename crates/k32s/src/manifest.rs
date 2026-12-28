use std::path::{Path, PathBuf};

use anyhow::{bail, ensure, Context, Result};
use proto::{esp32_pin_usable, round_up, Mode, Restart, RAM_STEP};
use serde::{Deserialize, Deserializer};

use crate::api::{Kind, Workload};

const DEFAULT_MEMORY: u32 = 64 * 1024;
const MAX_MEMORY: u32 = 2 * 1024 * 1024;
const MAX_REPLICAS: u32 = 100;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    kind: Kind,
    name: String,
    image: PathBuf,
    #[serde(default)]
    mode: Mode,
    replicas: Option<u32>,
    restart: Option<Restart>,
    #[serde(default)]
    resources: Resources,
    #[serde(default)]
    grants: Grants,
    #[serde(default)]
    arg: u32,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Resources {
    #[serde(default)]
    requests: Amounts,
    #[serde(default)]
    limits: Amounts,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Amounts {
    #[serde(default, deserialize_with = "cpu")]
    cpu: Option<u32>,
    #[serde(default, deserialize_with = "memory")]
    memory: Option<u32>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Grants {
    #[serde(default)]
    gpio: Vec<u8>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Quantity {
    Number(f64),
    Text(String),
}

fn quantity<'de, D: Deserializer<'de>>(d: D, units: &[(&str, f64)], plain: f64) -> Result<Option<u32>, D::Error> {
    let error = |text: &str| serde::de::Error::custom(format!("invalid quantity {text:?}"));
    let value = match Quantity::deserialize(d)? {
        Quantity::Number(n) => n * plain,
        Quantity::Text(text) => {
            let (number, scale) = units
                .iter()
                .find_map(|(unit, scale)| Some((text.strip_suffix(unit)?, *scale)))
                .unwrap_or((&text, plain));
            number.trim().parse::<f64>().map_err(|_| error(&text))? * scale
        }
    };
    if !(0.0..=u32::MAX as f64).contains(&value) {
        return Err(error(&value.to_string()));
    }
    Ok(Some(value.round() as u32))
}
fn cpu<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u32>, D::Error> {
    quantity(d, &[("m", 1.0)], 1000.0)
}
fn memory<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u32>, D::Error> {
    quantity(d, &[("Ki", 1024.0), ("Mi", 1048576.0)], 1.0)
}

pub struct Parsed {
    pub workload: Workload,
    pub elf: Vec<u8>,
}

pub fn load(file: &Path) -> Result<Vec<Parsed>> {
    let text = std::fs::read_to_string(file).with_context(|| format!("can't read {}", file.display()))?;
    let folder = file.parent().unwrap_or(Path::new("."));
    let mut out = Vec::new();
    for document in serde_yaml_ng::Deserializer::from_str(&text) {
        let manifest = Manifest::deserialize(document).with_context(|| format!("in {}", file.display()))?;
        let image = folder.join(&manifest.image);
        let elf = std::fs::read(&image).with_context(|| format!("can't read image {}", image.display()))?;
        let name = manifest.name.clone();
        let workload = resolve(manifest, &elf).with_context(|| format!("workload {name}"))?;
        out.push(Parsed { workload, elf });
    }
    ensure!(!out.is_empty(), "{} has no workloads", file.display());
    Ok(out)
}

fn resolve(m: Manifest, elf: &[u8]) -> Result<Workload> {
    let Resources { requests, limits } = m.resources;
    let memory = limits.memory.or(requests.memory).unwrap_or(DEFAULT_MEMORY);
    ensure!(requests.memory.unwrap_or(0) <= memory, "the memory request is above the limit");
    let replicas = m.replicas.unwrap_or(1);
    if m.kind == Kind::Job {
        ensure!(replicas == 1, "a Job runs once, so it can't have replicas");
    }
    let default_restart = if m.kind == Kind::Job { Restart::OnFailure } else { Restart::Always };
    let workload = Workload {
        name: m.name,
        kind: m.kind,
        image: blobstore::to_hex(&blobstore::digest(elf)),
        size: elf.len() as u32,
        mode: m.mode,
        replicas,
        restart: m.restart.unwrap_or(default_restart),
        cpu_request: requests.cpu.or(limits.cpu).unwrap_or(0),
        cpu_limit: limits.cpu.unwrap_or(1000),
        memory: round_up(memory.min(u32::MAX - RAM_STEP), RAM_STEP),
        gpio: m.grants.gpio,
        arg: m.arg,
    };
    check(&workload, elf)?;
    Ok(workload)
}

pub fn check(w: &Workload, elf: &[u8]) -> Result<()> {
    let name_ok = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-';
    ensure!(
        (1..=40).contains(&w.name.len()) && w.name.chars().all(name_ok) && !w.name.starts_with('-') && !w.name.ends_with('-'),
        "a name has 1 to 40 lowercase letters, digits and dashes"
    );
    ensure!(w.replicas <= MAX_REPLICAS, "at most {MAX_REPLICAS} replicas");
    if w.mode == Mode::Trusted {
        bail!("trusted mode isn't supported yet");
    }
    if w.kind == Kind::Job && w.restart == Restart::Always {
        bail!("a Job can't use restart: Always");
    }
    ensure!((1..=1000).contains(&w.cpu_limit), "the CPU limit must be between 1m and 1000m");
    ensure!(w.cpu_request <= w.cpu_limit, "the CPU request is above the limit");
    ensure!((RAM_STEP..=MAX_MEMORY).contains(&w.memory), "the memory limit must be between 1 byte and 2Mi");
    for (i, pin) in w.gpio.iter().enumerate() {
        ensure!(esp32_pin_usable(*pin), "GPIO {pin} doesn't exist or is used by the board itself");
        ensure!(!w.gpio[..i].contains(pin), "GPIO {pin} is listed twice");
    }
    let plan = loader::plan(elf, &loader::ESP32).map_err(|e| anyhow::anyhow!("the image can't run on an ESP32: {e:?}"))?;
    if plan.stack_top(&loader::ESP32, w.memory, loader::ESP32_MIN_STACK).is_err() {
        bail!("the memory limit is too small for the image's data and a stack");
    }
    Ok(())
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn elf(seed: u8) -> Vec<u8> {
        let mut elf = vec![0u8; 0x200];
        elf[..7].copy_from_slice(b"\x7fELF\x01\x01\x01");
        let mut put = |at: usize, bytes: &[u8]| elf[at..at + bytes.len()].copy_from_slice(bytes);
        put(16, &2u16.to_le_bytes());
        put(18, &94u16.to_le_bytes());
        put(20, &1u32.to_le_bytes());
        put(24, &0x4040_0100u32.to_le_bytes());
        put(28, &52u32.to_le_bytes());
        put(40, &52u16.to_le_bytes());
        put(42, &32u16.to_le_bytes());
        put(44, &1u16.to_le_bytes());
        for (i, word) in [1, 0x100, 0x4040_0100, 0x4040_0100, 0x100, 0x100, 5, 16u32].iter().enumerate() {
            put(52 + i * 4, &word.to_le_bytes());
        }
        put(0x180, &[seed]);
        elf
    }

    fn parse(yaml: &str) -> Result<Workload> {
        resolve(serde_yaml_ng::from_str(yaml)?, &elf(0))
    }

    #[test]
    fn reads_the_agreed_example() {
        let w = parse(
            "kind: Service\nname: blinky\nimage: ./blinky.elf\nmode: untrusted\nreplicas: 1\nrestart: Always\n\
             resources:\n  requests: { cpu: 100m, memory: 32Ki }\n  limits: { cpu: 250m, memory: 48Ki }\ngrants:\n  gpio: [25]\n",
        )
        .unwrap();
        assert_eq!((w.cpu_request, w.cpu_limit, w.memory), (100, 250, 64 * 1024));
        assert_eq!((w.gpio.as_slice(), w.restart), ([25].as_slice(), Restart::Always));
    }

    #[test]
    fn fills_in_defaults() {
        let w = parse("kind: Job\nname: a\nimage: x\n").unwrap();
        assert_eq!((w.restart, w.replicas, w.cpu_request, w.cpu_limit, w.memory), (Restart::OnFailure, 1, 0, 1000, 65536));
        let w = parse("kind: Service\nname: a\nimage: x\nresources: { limits: { cpu: 0.5 } }\n").unwrap();
        assert_eq!((w.restart, w.cpu_request, w.cpu_limit), (Restart::Always, 500, 500));
    }

    #[test]
    fn refuses_what_cannot_work() {
        for (extra, message) in [
            ("replica: 2", "unknown field"),
            ("mode: trusted", "trusted mode"),
            ("grants: { gpio: [6] }", "GPIO 6"),
            ("grants: { gpio: [25, 25] }", "twice"),
            ("resources: { limits: { cpu: 1500m } }", "1000m"),
            ("resources: { requests: { cpu: 300m }, limits: { cpu: 200m } }", "above the limit"),
            ("resources: { limits: { memory: 3Mi } }", "2Mi"),
            ("resources: { limits: { memory: lots } }", "quantity"),
            ("replicas: 101", "replicas"),
        ] {
            let error = format!("{:#}", parse(&format!("kind: Service\nname: a\nimage: x\n{extra}\n")).unwrap_err());
            assert!(error.contains(message), "{extra}: {error}");
        }
        assert!(parse("kind: Service\nname: Bad_Name\nimage: x\n").is_err());
        assert!(parse("kind: Job\nname: a\nimage: x\nreplicas: 2\n").is_err());
        assert!(parse("kind: Job\nname: a\nimage: x\nrestart: Always\n").is_err());
        let m = serde_yaml_ng::from_str("kind: Job\nname: a\nimage: x\n").unwrap();
        assert!(format!("{:#}", resolve(m, b"hello").unwrap_err()).contains("can't run"));
    }
}
