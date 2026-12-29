#[path = "../../../sdk/trusted/archive.rs"]
mod archive;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{bail, ensure, Context, Result};
use loader::{Kind, Trusted, ESP32_TRUSTED, TRUSTED_TLS};

const LINKER_SCRIPT: &str = include_str!("../../../sdk/trusted/trusted.ld");
const SHIM: &str = include_str!("../../../sdk/trusted/shim.c");
const WRAPPED: &str = include_str!("../../../sdk/trusted/wrapped.txt");
const CORE: &str = include_str!("../../../sdk/trusted/core.txt");
const RADIO: [&str; 9] = ["coexist", "core", "espnow", "mesh", "net80211", "phy", "pp", "rtc", "smartconfig"];
const OWN_NAMES: [&str; 4] = ["app_main", "esp_app_desc", "main", "rust_eh_personality"];
const KEPT_SETTINGS: [&str; 3] = ["CONFIG_ESP_MAIN_TASK_STACK_SIZE", "CONFIG_LOG_DEFAULT_LEVEL", "CONFIG_LOG_MAXIMUM_LEVEL"];
const DEFAULT_SETTINGS: &str = "CONFIG_ESP_MAIN_TASK_STACK_SIZE=3584\n";
const MAX_ROUNDS: usize = 20;

struct Tools {
    env: HashMap<String, String>,
    agent: PathBuf,
}

impl Tools {
    fn load(agent: &Path) -> Result<Self> {
        let script = agent.join("env.sh");
        ensure!(script.exists(), "{} not found, so run this in the k32s folder or pass --agent", script.display());
        let output = Command::new("zsh").arg("-c").arg(". ./env.sh >/dev/null && env -0").current_dir(agent).output()?;
        ensure!(output.status.success(), "{} failed", script.display());
        let text = String::from_utf8_lossy(&output.stdout);
        let env = text.split('\0').filter_map(|l| l.split_once('=')).map(|(k, v)| (k.into(), v.into())).collect();
        let flashed = agent.join("target/flashed").canonicalize().context("no agent build found, so run `k32s node flash` first")?;
        Ok(Tools { env, agent: flashed })
    }
    fn command(&self, program: &str, folder: &Path) -> Command {
        let mut command = Command::new(program);
        command.envs(&self.env).env_remove("RUSTUP_TOOLCHAIN").current_dir(folder);
        command
    }
    fn read(&self, program: &str, args: &[&str], folder: &Path) -> Result<String> {
        let output = self.command(program, folder).args(args).stderr(Stdio::inherit()).output()?;
        ensure!(output.status.success(), "{program} failed");
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }
    fn globals(&self, file: &Path) -> Result<BTreeMap<String, Vec<String>>> {
        let file = file.to_str().context("the path isn't valid text")?;
        let text = self.read("xtensa-esp32-elf-nm", &["-g", "--defined-only", file], Path::new("/"))?;
        let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (member, _, symbol) in archive::symbols(&text) {
            out.entry(member.into()).or_default().push(symbol.into());
        }
        Ok(out)
    }
}

fn setting(line: &str) -> Option<(&str, &str)> {
    if let Some(name) = line.strip_prefix("# ").and_then(|l| l.strip_suffix(" is not set")) {
        return Some((name, "n"));
    }
    line.split_once('=').filter(|(k, _)| k.starts_with("CONFIG_"))
}

fn kept_settings(files: &[PathBuf]) -> Result<String> {
    let mut out = DEFAULT_SETTINGS.to_string();
    for file in files {
        for line in fs::read_to_string(file)?.lines() {
            if setting(line).is_some_and(|(k, _)| KEPT_SETTINGS.iter().any(|kept| k.starts_with(kept))) {
                out += line;
                out.push('\n');
            }
        }
    }
    Ok(out)
}

fn ignored_settings(requested: &[PathBuf], result: &str) -> Result<Vec<String>> {
    let got: HashMap<&str, &str> = result.lines().filter_map(setting).collect();
    let mut asked = BTreeMap::new();
    for file in requested {
        for (name, value) in fs::read_to_string(file)?.lines().filter_map(setting) {
            asked.insert(name.to_string(), value.to_string());
        }
    }
    let ignored = asked.iter().filter(|(name, value)| got.get(name.as_str()).unwrap_or(&"n") != value);
    Ok(ignored.map(|(name, value)| format!("{name}={value}")).collect())
}

fn project_settings(project: &Path) -> Vec<PathBuf> {
    ["sdkconfig.defaults", "sdkconfig.defaults.esp32", "sdkconfig"].iter().map(|name| project.join(name)).filter(|p| p.exists()).collect()
}

fn configure(tools: &Tools, project: &Path, build: &Path) -> Result<()> {
    let requested = project_settings(project);
    let mut files = requested.clone();
    let kept = build.join("kept.defaults");
    fs::write(&kept, kept_settings(&files)?)?;
    files.push(tools.agent.join("sdkconfig"));
    files.push(kept);
    let files: Vec<String> = files.iter().map(|f| f.display().to_string()).collect();
    let config = build.join("sdkconfig");
    if config.exists() {
        fs::remove_file(&config)?;
    }
    let idf = PathBuf::from(tools.env.get("IDF_PATH").context("IDF_PATH isn't set")?).join("tools/idf.py");
    let mut command = tools.command("python", project);
    command.arg(idf).arg("-B").arg(build.join("idf")).arg("-DIDF_TARGET=esp32");
    command.arg(format!("-DSDKCONFIG={}", config.display())).arg(format!("-DSDKCONFIG_DEFAULTS={}", files.join(";")));
    run_quietly(command.arg("reconfigure"), &build.join("configure.log"), "configuring the project failed")?;
    for line in ignored_settings(&requested, &fs::read_to_string(&config)?)? {
        println!("ignored {line}: the agent's setting is used instead");
    }
    Ok(())
}

fn run_quietly(command: &mut Command, log: &Path, failure: &str) -> Result<()> {
    let file = fs::File::create(log)?;
    let status = command.stdout(file.try_clone()?).stderr(file).status()?;
    if !status.success() {
        let text = fs::read_to_string(log).unwrap_or_default();
        let lines: Vec<&str> = text.lines().collect();
        bail!("{failure}. The last lines of {}:\n{}", log.display(), lines[lines.len().saturating_sub(30)..].join("\n"));
    }
    Ok(())
}

#[derive(Debug, Default, PartialEq)]
struct Inputs {
    flags: Vec<String>,
    libraries: Vec<String>,
}

fn link_inputs(command: &str) -> Inputs {
    let words: Vec<String> = split_words(command);
    let mut out = Inputs::default();
    let mut words = words.into_iter().peekable();
    while let Some(word) = words.next() {
        if word == "-T" || word == "-u" || word == "-o" {
            let value = words.next().unwrap_or_default();
            if word == "-T" && (value.contains(".rom.") || value.contains("rom.") || value.contains("peripherals")) {
                out.flags.extend([word, value]);
            }
        } else if word.starts_with("-L") || word.starts_with("-Wl,--wrap=") {
            push_new(&mut out.flags, word);
        } else if word.ends_with(".a") || word.starts_with("-l") {
            push_new(&mut out.libraries, word);
        }
    }
    out
}

fn push_new(list: &mut Vec<String>, word: String) {
    if !list.contains(&word) {
        list.push(word);
    }
}

fn split_words(text: &str) -> Vec<String> {
    let (mut out, mut word, mut quoted, mut escaped) = (Vec::new(), String::new(), None, false);
    for c in text.chars() {
        match (c, quoted) {
            _ if escaped => {
                word.push(c);
                escaped = false;
            }
            ('\\', None | Some('"')) => escaped = true,
            ('"' | '\'', None) => quoted = Some(c),
            (c, Some(q)) if c == q => quoted = None,
            (c, None) if c.is_whitespace() => {
                if !word.is_empty() {
                    out.push(std::mem::take(&mut word));
                }
            }
            (c, _) => word.push(c),
        }
    }
    if !word.is_empty() {
        out.push(word);
    }
    out
}

#[derive(Clone, Debug, PartialEq)]
struct Pulled {
    library: String,
    member: String,
    reason: String,
}

fn pulled(map: &str) -> Vec<Pulled> {
    let section = map.split("\nArchive member included").nth(1).or_else(|| map.strip_prefix("Archive member included")).unwrap_or("");
    let mut out: Vec<Pulled> = Vec::new();
    for line in section.lines().skip(1) {
        if line.starts_with("Discarded input sections") || line.starts_with("Memory Configuration") {
            break;
        }
        if line.starts_with(' ') {
            if let Some(last) = out.last_mut() {
                last.reason = line.trim().into();
            }
        } else if let Some((library, member)) = line.trim_end().strip_suffix(')').and_then(|l| l.rsplit_once('(')) {
            out.push(Pulled { library: library.into(), member: member.into(), reason: String::new() });
        }
    }
    out
}

fn short_name(library: &str) -> &str {
    let file = library.rsplit('/').next().unwrap_or(library);
    file.strip_prefix("lib").and_then(|f| f.strip_suffix(".a")).unwrap_or(file)
}

fn needs_core(pulled: &[Pulled]) -> BTreeSet<String> {
    let core = |p: &&Pulled| {
        let name = short_name(&p.library);
        CORE.lines().any(|c| c == name) || RADIO.contains(&name)
    };
    pulled
        .iter()
        .filter(core)
        .map(|p| {
            let symbol = p.reason.rsplit_once('(').map_or("", |(_, s)| s.trim_end_matches(')'));
            format!("{symbol} (from {})", short_name(&p.library))
        })
        .collect()
}

fn thread_locals(readelf: &str) -> BTreeMap<u32, Vec<String>> {
    let mut out: BTreeMap<u32, Vec<String>> = BTreeMap::new();
    for line in readelf.lines() {
        if let [_, at, _, "TLS", "GLOBAL", _, _, name] = line.split_whitespace().collect::<Vec<_>>()[..] {
            if let Ok(at) = u32::from_str_radix(at, 16) {
                out.entry(at).or_default().push(name.into());
            }
        }
    }
    out
}

fn thread_local_shim(locals: &BTreeMap<u32, Vec<String>>, end: u32) -> String {
    let mut out = String::from(".section .tdata.k32s_agent,\"awT\",@progbits\n");
    for (at, names) in locals.iter().filter(|(at, _)| **at < end) {
        out += &format!(".org {at}\n");
        for name in names {
            out += &format!(".global {name}\n.type {name}, @object\n{name}:\n");
        }
    }
    out + &format!(".org {end}\n")
}

fn from_rust(symbol: &str) -> bool {
    let hash = symbol.strip_suffix('E').and_then(|s| s.rsplit_once("17h")).is_some_and(|(_, h)| h.len() == 16);
    symbol.starts_with("_R") || symbol.starts_with("__rust") || symbol.starts_with("_ZN") && hash
}

struct Linker<'a> {
    tools: &'a Tools,
    idf: PathBuf,
    out: PathBuf,
    inputs: Inputs,
}

impl Linker<'_> {
    fn attempt(&self, dropped: &BTreeSet<String>, tls: u32) -> Result<Vec<Pulled>> {
        let (list, symbols, map) = (self.out.join("dropped.txt"), self.out.join("agent.sym"), self.out.join("app.map"));
        fs::write(&list, dropped.iter().map(|s| format!("{s}\n")).collect::<String>())?;
        let mut copy = self.tools.command("xtensa-esp32-elf-objcopy", &self.out);
        copy.arg("--extract-symbol").arg(format!("--strip-symbols={}", list.display()));
        let status = copy.arg(self.tools.agent.join("agent.elf")).arg(&symbols).status()?;
        ensure!(status.success(), "can't read the agent's symbols");
        let mut link = self.tools.command("xtensa-esp32-elf-g++", &self.idf);
        link.args(["@toolchain/cxxflags", "@toolchain/ldflags", "-nostartfiles", "-fno-lto", "-Wl,--gc-sections"]);
        link.args(["-Wl,--no-warn-rwx-segments", "-Wl,--no-warn-mismatch", "-Wl,-z,max-page-size=0x10000"]);
        link.arg(format!("-Wl,-Map={}", map.display())).arg(format!("-Wl,--just-symbols={}", symbols.display()));
        link.arg(format!("-Wl,--defsym=k32s_tls_offset={},--defsym=k32s_tls_end={}", tls + 4, tls + TRUSTED_TLS));
        link.args(&self.inputs.flags).args(WRAPPED.lines().map(|w| format!("-Wl,--wrap={w}")));
        link.arg("-T").arg(self.out.join("trusted.ld")).args([self.out.join("shim.o"), self.out.join("locals.o")]);
        link.arg("-Wl,--start-group").args(&self.inputs.libraries).arg("-Wl,--end-group");
        link.arg("-o").arg(self.out.join("app.debug.elf"));
        let output = link.output()?;
        let text = String::from_utf8_lossy(&output.stderr);
        let found = pulled(&fs::read_to_string(&map).unwrap_or_default());
        if !output.status.success() {
            let missing: BTreeSet<&str> = text.lines().filter_map(|l| Some(l.split_once("undefined reference to ")?.1)).collect();
            let other: Vec<&str> =
                text.lines().filter(|l| l.contains("k32s:") || l.contains("overlaps") || l.contains("multiple def")).collect();
            let core = needs_core(&found);
            ensure!(core.is_empty(), "{}", core_message(&core));
            ensure!(missing.is_empty(), "linking failed: nothing defines {}", missing.into_iter().collect::<Vec<_>>().join(", "));
            bail!("linking failed:\n{}", if other.is_empty() { text.into_owned() } else { other.join("\n") });
        }
        Ok(found)
    }

    fn link(&self) -> Result<()> {
        let agent = self.tools.read("xtensa-esp32-elf-nm", &["-g", "--defined-only", "agent.elf"], &self.tools.agent)?;
        let locals = thread_locals(&self.tools.read("xtensa-esp32-elf-readelf", &["-sW", "agent.elf"], &self.tools.agent)?);
        let tls = locals.iter().find(|(_, names)| names.iter().any(|n| n == "k32s_app_tls")).map(|(at, _)| *at);
        let tls = tls.context("the flashed agent is too old for this, so run `k32s node flash` again")?;
        fs::write(self.out.join("locals.S"), thread_local_shim(&locals, tls))?;
        let mut assemble = self.tools.command("xtensa-esp32-elf-gcc", &self.out);
        ensure!(assemble.args(["-c", "locals.S", "-o", "locals.o"]).status()?.success(), "assembling the startup code failed");
        let shared: HashSet<&str> = locals.values().flatten().map(String::as_str).collect();
        let known: HashSet<&str> = agent.lines().filter_map(|l| l.rsplit(' ').next()).collect();
        let own = |s: &&&str| OWN_NAMES.contains(*s) || shared.contains(**s) || s.starts_with("k32s_") || from_rust(s);
        let mut dropped: BTreeSet<String> = known.iter().filter(own).map(|s| s.to_string()).collect();
        let mut defines: HashMap<String, BTreeMap<String, Vec<String>>> = HashMap::new();
        for _ in 0..MAX_ROUNDS {
            let found = self.attempt(&dropped, tls)?;
            let before = dropped.len();
            for p in &found {
                if !defines.contains_key(&p.library) {
                    defines.insert(p.library.clone(), self.tools.globals(&self.idf.join(&p.library))?);
                }
                let names = defines[&p.library].get(&p.member).map_or(&[][..], |v| v);
                dropped.extend(names.iter().filter(|n| known.contains(n.as_str())).cloned());
            }
            if dropped.len() == before {
                let core = needs_core(&found);
                ensure!(core.is_empty(), "{}", core_message(&core));
                return Ok(());
            }
        }
        bail!("can't separate the app's libraries from the agent's")
    }
}

fn core_message(core: &BTreeSet<String>) -> String {
    let list: Vec<&str> = core.iter().map(String::as_str).collect();
    format!("the app needs parts of ESP-IDF that only the agent can run, and the agent doesn't have them: {}", list.join(", "))
}

pub fn run(project: &Path, agent: &Path) -> Result<()> {
    let tools = Tools::load(agent)?;
    let project = project.canonicalize().with_context(|| format!("can't open {}", project.display()))?;
    ensure!(project.join("CMakeLists.txt").exists(), "{} isn't an ESP-IDF project: it has no CMakeLists.txt", project.display());
    let out = project.join("build-k32s");
    fs::create_dir_all(&out)?;
    println!("Configuring {}", project.display());
    configure(&tools, &project, &out)?;

    let idf = out.join("idf");
    let about: serde_json::Value = serde_json::from_slice(&fs::read(idf.join("project_description.json"))?)?;
    let elf = about["app_elf"].as_str().context("ESP-IDF didn't name the app")?;
    let command = tools.read("ninja", &["-t", "commands", "-s", elf], &idf)?;
    let inputs = link_inputs(&command);
    let targets: Vec<&String> = inputs.libraries.iter().filter(|l| l.ends_with(".a") && !l.starts_with('/')).collect();
    println!("Compiling");
    run_quietly(tools.command("ninja", &idf).args(targets), &out.join("compile.log"), "compiling failed")?;

    println!("Linking against the agent");
    let config = fs::read_to_string(out.join("sdkconfig"))?;
    let stack =
        config.lines().filter_map(setting).find(|(k, _)| *k == "CONFIG_ESP_MAIN_TASK_STACK_SIZE").context("no main task stack size")?.1;
    let id = blobstore::digest(&fs::read(tools.agent.join("agent.elf"))?);
    let id: Vec<String> = id[..8].iter().map(|b| b.to_string()).collect();
    fs::write(out.join("shim.c"), SHIM)?;
    fs::write(out.join("trusted.ld"), LINKER_SCRIPT)?;
    let mut shim = tools.command("xtensa-esp32-elf-gcc", &out);
    shim.args(["-Os", "-mlongcalls", "-c", "shim.c", "-o", "shim.o"]);
    shim.arg(format!("-DK32S_AGENT={}", id.join(","))).arg(format!("-DK32S_STACK={stack}"));
    ensure!(shim.status()?.success(), "compiling the startup code failed");
    Linker { tools: &tools, idf, out: out.clone(), inputs }.link()?;

    let image = out.join(Path::new(elf).file_name().context("the app has no name")?);
    let status = tools.command("xtensa-esp32-elf-objcopy", &out).arg("--strip-all").arg("app.debug.elf").arg(&image).status()?;
    ensure!(status.success(), "can't write {}", image.display());
    let data = fs::read(&image)?;
    let bad = |e: loader::Error| anyhow::anyhow!("the app doesn't fit k32s: {e:?}");
    let plan = loader::plan(&data, &ESP32_TRUSTED).map_err(bad)?;
    Trusted::read(&data, &plan).map_err(bad)?;
    let used: u32 = plan.segments().iter().filter(|s| s.kind == Kind::Data).map(|s| s.mem_len).sum();
    println!("Built {} ({} KB, {} KB of static data)", image.display(), data.len().div_ceil(1024), used.div_ceil(1024));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_link_command() {
        let inputs = link_inputs(
            r#": && /x/g++ @"/a b/cxxflags" -Wl,--Map=x.map -T esp32.rom.ld -T memory.ld -T esp32.peripherals.ld a.c.obj -o app.elf \
            -L/idf/ld "-L/my project/lib" esp-idf/main/libmain.a esp-idf/main/libmain.a /abs/libxt_hal.a -u app_main -lc -Wl,--wrap=longjmp && :"#,
        );
        assert_eq!(
            inputs.flags,
            ["-T", "esp32.rom.ld", "-T", "esp32.peripherals.ld", "-L/idf/ld", "-L/my project/lib", "-Wl,--wrap=longjmp"]
        );
        assert_eq!(inputs.libraries, ["esp-idf/main/libmain.a", "/abs/libxt_hal.a", "-lc"]);
    }

    #[test]
    fn finds_core_parts_the_agent_lacks() {
        let map = "Archive member included to satisfy reference by file (symbol)\n\n\
                   esp-idf/main/libmain.a(main.c.obj)\n                              shim.o (app_main)\n\
                   /idf/lib/libnet80211.a(ieee80211_x.o)\n                              x.a(y.o) (esp_wifi_x)\n\n\
                   Discarded input sections\nesp-idf/heap/libheap.a(heap.c.obj)\n";
        let found = pulled(map);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].member, "main.c.obj");
        assert_eq!(needs_core(&found).into_iter().collect::<Vec<_>>(), ["esp_wifi_x (from net80211)"]);
    }

    #[test]
    fn places_thread_locals_like_the_agent() {
        let locals = thread_locals(
            "  5851: 00000000     4 TLS     GLOBAL DEFAULT   17 errno\n  7255: 00000010     8 TLS     GLOBAL DEFAULT   17 _tls_rand_next\n\
             \x20 7670: 00000018     0 TLS     GLOBAL DEFAULT   17 k32s_app_tls\n  5524: 00000008     4 OBJECT  GLOBAL DEFAULT   17 other\n",
        );
        assert_eq!(locals.keys().copied().collect::<Vec<_>>(), [0, 0x10, 0x18]);
        let shim = thread_local_shim(&locals, 0x18);
        assert!(shim.contains(".org 16\n.global _tls_rand_next\n") && !shim.contains("k32s_app_tls") && shim.ends_with(".org 24\n"));
    }

    #[test]
    fn tells_rust_names_apart() {
        assert!(from_rust("_ZN4core3fmt5write17h0123456789abcdefE") && from_rust("_RNvC3foo3bar"));
        assert!(!from_rust("_ZN3nvs15NVSHandleLocked6commitEv") && !from_rust("printf"));
    }

    #[test]
    fn keeps_and_reports_settings() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("sdkconfig.defaults");
        fs::write(&file, "CONFIG_ESP_MAIN_TASK_STACK_SIZE=9000\nCONFIG_BLINK=5\nCONFIG_FREERTOS_HZ=100\n# CONFIG_X is not set\n").unwrap();
        assert!(kept_settings(std::slice::from_ref(&file)).unwrap().ends_with("CONFIG_ESP_MAIN_TASK_STACK_SIZE=9000\n"));
        let ignored = ignored_settings(&[file], "CONFIG_ESP_MAIN_TASK_STACK_SIZE=9000\nCONFIG_BLINK=5\nCONFIG_FREERTOS_HZ=1000\n").unwrap();
        assert_eq!(ignored, ["CONFIG_FREERTOS_HZ=100"]);
    }

    #[test]
    fn reports_overridden_menuconfig_values() {
        let project = tempfile::tempdir().unwrap();
        std::fs::write(project.path().join("sdkconfig.defaults"), "CONFIG_A=1\n").unwrap();
        std::fs::write(project.path().join("sdkconfig"), "CONFIG_A=2\nCONFIG_B=y\n").unwrap();
        let files = project_settings(project.path());
        assert_eq!(ignored_settings(&files, "CONFIG_A=2\n").unwrap(), ["CONFIG_B=y"]);
    }
}
