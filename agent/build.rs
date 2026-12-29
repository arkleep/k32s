#[path = "../sdk/trusted/archive.rs"]
mod archive;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::{env, fs};

const CORE: &str = include_str!("../sdk/trusted/core.txt");
const WRAPPED: &str = include_str!("../sdk/trusted/wrapped.txt");
const VECTOR_PAGE: &str = "ASSERT(_iram_end <= 0x4009E000, \"instruction RAM is full: the last 8 KB are for isolated workloads\")\n";
const WRAPPED_FOR_APPS_ONLY: [&str; 2] = ["vTaskPrioritySet", "uxTaskPriorityGet"];
const UNLINKABLE: &str = "phy_track_pll phy_track_pll_init phy_track_pll_deinit esp_netif_ppp_set_auth";
const UNLINKABLE_FILES: &str = "slipif.c.obj esp_wifi_remote_net2.c.obj btbb_init.c.obj";

fn globals(library: &Path) -> Vec<String> {
    let output = Command::new("xtensa-esp32-elf-nm").args(["-g", "--defined-only"]).arg(library).output().expect("run nm");
    assert!(output.status.success(), "nm failed on {}", library.display());
    let text = String::from_utf8(output.stdout).expect("nm output");
    archive::symbols(&text)
        .filter(|(file, kind, name)| {
            matches!(*kind, "T" | "D" | "B" | "R")
                && !UNLINKABLE_FILES.split_whitespace().any(|f| f == *file)
                && !UNLINKABLE.split_whitespace().any(|s| s == *name)
        })
        .map(|(_, _, name)| name.to_string())
        .collect()
}

fn idf_build() -> PathBuf {
    let out = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let build = out.ancestors().find(|p| p.file_name().is_some_and(|n| n == "build")).expect("cargo's build folder");
    let found = fs::read_dir(build.join("esp-idf-sys")).expect("esp-idf-sys").flatten().map(|e| e.path().join("out/build"));
    let newest = found
        .filter(|p| p.join("libespidf.elf").exists())
        .max_by_key(|p| fs::metadata(p.join("libespidf.elf")).unwrap().modified().unwrap());
    newest.expect("the ESP-IDF build")
}

fn main() {
    embuild::espidf::sysenv::output();
    if env::var("TARGET").unwrap() == "xtensa-esp32s3-espidf" {
        return;
    }
    let build = idf_build();
    let mut symbols = Vec::new();
    for name in CORE.lines() {
        symbols.extend(globals(&build.join(format!("esp-idf/{name}/lib{name}.a"))));
    }
    let options = PathBuf::from(env::var("OUT_DIR").unwrap()).join("whole.txt");
    let wanted: Vec<String> = symbols.iter().map(|s| format!("--undefined={s}")).collect();
    fs::write(&options, wanted.join("\n")).expect("write whole.txt");
    println!("cargo:rustc-link-arg-bins=-Wl,@{}", options.display());
    let page = options.with_file_name("vector_page.ld");
    fs::write(&page, VECTOR_PAGE).expect("write vector_page.ld");
    println!("cargo:rustc-link-arg-bins={}", page.display());
    if env::var_os("CARGO_FEATURE_SELFTEST").is_none() {
        for name in WRAPPED.lines() {
            println!("cargo:rustc-link-arg-bins=-Wl,--undefined=__wrap_{name}");
            if !WRAPPED_FOR_APPS_ONLY.contains(&name) {
                println!("cargo:rustc-link-arg-bins=-Wl,--wrap={name}");
            }
        }
    }
    for file in ["build.rs", "../sdk/trusted/archive.rs", "../sdk/trusted/core.txt", "../sdk/trusted/wrapped.txt"] {
        println!("cargo:rerun-if-changed={file}");
    }
}
