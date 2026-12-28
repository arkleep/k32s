use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{bail, ensure, Context, Result};
use proto::NodeConfig;

fn find_port() -> Result<String> {
    let names = ["cu.usbserial", "cu.usbmodem", "cu.SLAB", "cu.wchusb", "ttyUSB", "ttyACM"];
    let mut found: Vec<PathBuf> = std::fs::read_dir("/dev")?.filter_map(|e| Some(e.ok()?.path())).collect();
    found.retain(|p| p.file_name().is_some_and(|f| names.iter().any(|n| f.to_string_lossy().starts_with(n))));
    match found.as_slice() {
        [one] => Ok(one.display().to_string()),
        [] => bail!("no board found on USB, so pass --port"),
        many => bail!("several boards found, so pass --port with one of: {many:?}"),
    }
}

pub fn encode(config: &NodeConfig) -> Result<Vec<u8>> {
    let json = serde_json::to_vec(config)?;
    let mut out = (json.len() as u32).to_le_bytes().to_vec();
    out.extend(json);
    ensure!(out.len() <= NodeConfig::FLASH_LEN, "the node config is too long");
    out.resize(NodeConfig::FLASH_LEN, 0xFF);
    Ok(out)
}

pub fn read_config(path: &Path) -> Result<NodeConfig> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("can't read {}. Copy node.example.toml to node.toml and fill it in", path.display()))?;
    let config: NodeConfig = toml::from_str(&text).map_err(|e| anyhow::anyhow!("{}: {}", path.display(), e.message()))?;
    ensure!((1..=32).contains(&config.ssid.len()), "the ssid must have 1 to 32 characters");
    let password = config.password.len();
    ensure!(password == 0 || (8..=64).contains(&password), "a Wi-Fi password has 8 to 64 characters");
    Ok(config)
}

pub fn run(config: &Path, agent: &Path, port: Option<String>) -> Result<()> {
    let config = read_config(config)?;
    let port = port.map_or_else(find_port, Ok)?;
    let script = agent.join("flash.sh");
    ensure!(script.exists(), "{} not found, so run this in the k32s folder or pass --agent", script.display());
    let mut file = tempfile::NamedTempFile::new()?;
    file.write_all(&encode(&config)?)?;
    println!("Flashing {port} to join {:?}", config.ssid);
    let mut command = Command::new(&script);
    command.env_remove("RUSTUP_TOOLCHAIN").arg(&port).arg("--config").arg(file.path()).arg("--no-monitor");
    let status = command.status()?;
    ensure!(status.success(), "flashing failed");
    println!("Done. The node joins on its own: check with `k32s get nodes`.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_the_config() {
        let read = |text: &str| {
            let mut file = tempfile::NamedTempFile::new().unwrap();
            file.write_all(text.as_bytes()).unwrap();
            read_config(file.path())
        };
        let config = read("ssid = \"home\"\npassword = \"12345678\"\n").unwrap();
        let image = encode(&config).unwrap();
        let len = u32::from_le_bytes(image[..4].try_into().unwrap()) as usize;
        assert_eq!(serde_json::from_slice::<NodeConfig>(&image[4..4 + len]).unwrap(), config);
        assert!(read("ssid = \"home\"\npassword = \"short\"\n").is_err());
        let error = read("ssid = \"home\"\npassword = \"secret-one\n").unwrap_err().to_string();
        assert!(!error.contains("secret-one"), "{error}");
    }
}
