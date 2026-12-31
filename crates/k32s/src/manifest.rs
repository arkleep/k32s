use std::path::{Path, PathBuf};

use anyhow::{bail, ensure, Context, Result};
use loader::{Trusted, ESP32_TRUSTED};
use proto::{esp32_pin_usable, round_up, Mode, Restart, RAM_STEP, SRAM_STEP};
use serde::{Deserialize, Deserializer};

use crate::api::{Kind, Workload};

const DEFAULT_MEMORY: u32 = 64 * 1024;
const DEFAULT_TRUSTED_MEMORY: u32 = 256 * 1024;
const DEFAULT_SRAM: u32 = 32 * 1024;
const MAX_SRAM: u32 = 128 * 1024;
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
    limits: Limits,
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
struct Limits {
    #[serde(default, deserialize_with = "cpu")]
    cpu: Option<u32>,
    #[serde(default, deserialize_with = "memory")]
    memory: Option<u32>,
    #[serde(default, deserialize_with = "memory")]
    sram: Option<u32>,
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
            let (number, scale) = units.iter().find_map(|(unit, scale)| Some((text.strip_suffix(unit)?, *scale))).unwrap_or((&text, plain));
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
    let trusted = m.mode == Mode::Trusted;
    let default_memory = if trusted { DEFAULT_TRUSTED_MEMORY } else { DEFAULT_MEMORY };
    let memory = limits.memory.or(requests.memory).unwrap_or(default_memory);
    let sram = limits.sram.unwrap_or(if trusted { DEFAULT_SRAM } else { 0 });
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
        packed: !trusted && loader::plan(elf, &loader::ESP32).is_ok_and(|plan| plan.packed()),
        mode: m.mode,
        replicas,
        restart: m.restart.unwrap_or(default_restart),
        cpu_request: requests.cpu.or(limits.cpu).unwrap_or(0),
        cpu_limit: limits.cpu.unwrap_or(1000),
        memory: round_up(memory.min(u32::MAX - RAM_STEP), RAM_STEP),
        sram: round_up(sram.min(u32::MAX - SRAM_STEP), SRAM_STEP),
        gpio: m.grants.gpio,
        arg: m.arg,
        agent: if trusted { Some(proto::AgentId(trusted_header(elf)?.agent)) } else { None },
    };
    check(&workload, elf)?;
    Ok(workload)
}

fn trusted_header(elf: &[u8]) -> Result<Trusted> {
    let plan = loader::plan(elf, &ESP32_TRUSTED);
    plan.and_then(|p| Trusted::read(elf, &p)).map_err(|e| anyhow::anyhow!("not a trusted image, so build it with `k32s build`: {e:?}"))
}

pub fn check(w: &Workload, elf: &[u8]) -> Result<()> {
    let name_ok = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-';
    ensure!(
        (1..=40).contains(&w.name.len()) && w.name.chars().all(name_ok) && !w.name.starts_with('-') && !w.name.ends_with('-'),
        "a name has 1 to 40 lowercase letters, digits and dashes"
    );
    ensure!(w.replicas <= MAX_REPLICAS, "at most {MAX_REPLICAS} replicas");
    if w.kind == Kind::Job && w.restart == Restart::Always {
        bail!("a Job can't use restart: Always");
    }
    ensure!((1..=1000).contains(&w.cpu_limit), "the CPU limit must be between 1m and 1000m");
    ensure!(w.cpu_request <= w.cpu_limit, "the CPU request is above the limit");
    let (most, name) = if w.mode == Mode::Trusted { (ESP32_TRUSTED.data.len, "1984Ki") } else { (MAX_MEMORY, "2Mi") };
    ensure!((RAM_STEP..=most).contains(&w.memory), "the memory limit must be between 1 byte and {name}");
    ensure!(w.memory.is_multiple_of(RAM_STEP), "memory must use 32Ki steps");
    ensure!(w.sram.is_multiple_of(SRAM_STEP), "sram must use 8Ki steps");
    for (i, pin) in w.gpio.iter().enumerate() {
        ensure!(esp32_pin_usable(*pin), "GPIO {pin} doesn't exist or is used by the board itself");
        ensure!(!w.gpio[..i].contains(pin), "GPIO {pin} is listed twice");
    }
    if w.mode == Mode::Trusted {
        ensure!((SRAM_STEP..=MAX_SRAM).contains(&w.sram), "the sram limit must be between 1 byte and 128Ki");
        ensure!(w.arg == 0, "arg only works in untrusted mode");
        ensure!(!w.packed, "trusted apps need dedicated flash pages");
        let header = trusted_header(elf)?;
        ensure!(w.agent == Some(proto::AgentId(header.agent)), "the agent version is wrong");
        header.check_limits(w.memory, w.sram).map_err(anyhow::Error::msg)?;
        return Ok(());
    }
    ensure!(w.sram == 0 && w.agent.is_none(), "sram only works in trusted mode");
    let plan = loader::plan(elf, &loader::ESP32).map_err(|e| anyhow::anyhow!("the image can't run on an ESP32: {e:?}"))?;
    ensure!(w.packed == plan.packed(), "the flash layout does not match the ELF, rebuild the CLI and reapply");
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

    pub fn trusted_elf(agent: [u8; 8]) -> Vec<u8> {
        let mut elf = elf(0);
        let mut put = |at: usize, words: &[u32]| {
            words.iter().enumerate().for_each(|(i, w)| elf[at + i * 4..at + i * 4 + 4].copy_from_slice(&w.to_le_bytes()));
        };
        put(44, &[2]);
        put(52, &[1, 0, 0x3F70_0000, 0x3F70_0000, 0x180, 0x180, 4, 16]);
        put(84, &[1, 0x180, 0x4030_0180, 0x4030_0180, 0x80, 0x80, 5, 16]);
        put(24, &[0x4030_0180]);
        put(0x10C, &[3584, 0x3FA1_9000, 0x3F70_0140, 0, 0]);
        elf[0x100..0x104].copy_from_slice(b"K32T");
        elf[0x104..0x10C].copy_from_slice(&agent);
        elf
    }

    #[test]
    fn reads_a_trusted_workload() {
        let parse = |limits: &str| {
            let yaml = format!("kind: Service\nname: a\nimage: x\nmode: trusted\nresources: {{ limits: {{ {limits} }} }}\n");
            resolve(serde_yaml_ng::from_str(&yaml)?, &trusted_elf([1, 2, 3, 4, 5, 6, 7, 0xAB]))
        };
        let w = parse("sram: 40000").unwrap();
        assert_eq!((w.memory, w.sram, w.agent.map(String::from)), (256 * 1024, 40 * 1024, Some("01020304050607ab".to_string())));
        for (limits, message) in [("memory: 32Ki", "too small"), ("memory: 2Mi", "1984Ki"), ("sram: 200Ki", "128Ki")] {
            let error = format!("{:#}", parse(limits).unwrap_err());
            assert!(error.contains(message), "{limits}: {error}");
        }
    }

    fn parse(yaml: &str) -> Result<Workload> {
        resolve(serde_yaml_ng::from_str(yaml)?, &elf(0))
    }

    #[test]
    fn derives_storage_from_the_elf_and_rejects_mismatched_declarations() {
        let mut packed = elf(0);
        let entry = loader::IRAM_CODE.start.to_le_bytes();
        packed[24..28].copy_from_slice(&entry);
        packed[60..64].copy_from_slice(&entry);
        let manifest = serde_yaml_ng::from_str("kind: Service\nname: a\nimage: x\n").unwrap();
        let mut w = resolve(manifest, &packed).unwrap();
        assert!(w.packed);
        assert!(check(&w, &elf(0)).is_err());
        w.packed = false;
        assert!(check(&w, &packed).is_err());
        let mut trusted = resolve(serde_yaml_ng::from_str("kind: Service\nname: t\nimage: x\nmode: trusted\n").unwrap(), &trusted_elf([1; 8])).unwrap();
        trusted.packed = true;
        assert!(check(&trusted, &trusted_elf([1; 8])).is_err());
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
            ("mode: trusted", "k32s build"),
            ("resources: { limits: { sram: 16Ki } }", "trusted mode"),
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

    #[test]
    fn empty_tls_needs_no_bytes_after_the_constants() {
        let mut elf = trusted_elf([1; 8]);
        elf[0x114..0x118].copy_from_slice(&0x3f70_019cu32.to_le_bytes());
        assert!(trusted_header(&elf).is_ok());
        elf[0x118..0x11c].copy_from_slice(&1u32.to_le_bytes());
        assert!(trusted_header(&elf).is_err());
    }

    #[test]
    fn rejects_tls_overlapping_the_ownership_word() {
        let mut elf = trusted_elf([1; 8]);
        elf[0x114..0x118].copy_from_slice(&0x3f70_0000u32.to_le_bytes());
        for len in 124..=128u32 {
            elf[0x118..0x11c].copy_from_slice(&len.to_le_bytes());
            assert_eq!(trusted_header(&elf).is_ok(), len == 124, "{len}");
        }
    }

    #[test]
    fn refuses_a_main_stack_larger_than_sram() {
        let mut elf = trusted_elf([1; 8]);
        elf[0x10c..0x110].copy_from_slice(&65536u32.to_le_bytes());
        let job = serde_yaml_ng::from_str("kind: Job\nname: a\nimage: x\nmode: trusted\n").unwrap();
        assert!(resolve(job, &elf).unwrap_err().to_string().contains("stack"));
    }

    #[test]
    fn direct_apply_requires_whole_memory_steps() {
        let elf = trusted_elf([1; 8]);
        let job = serde_yaml_ng::from_str("kind: Job\nname: a\nimage: x\nmode: trusted\n").unwrap();
        let w = resolve(job, &elf).unwrap();
        assert!(check(&Workload { sram: 8193, ..w.clone() }, &elf).is_err());
        assert!(check(&Workload { memory: 65537, ..w }, &elf).is_err());
    }
}
