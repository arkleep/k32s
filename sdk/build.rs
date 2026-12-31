fn main() {
    println!("cargo:rerun-if-changed=esp32.x");
    println!("cargo:rerun-if-changed=esp32-xip.x");
    println!("cargo:rerun-if-changed=src");
}
