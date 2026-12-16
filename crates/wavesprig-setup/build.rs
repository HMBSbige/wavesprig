use winresource::WindowsResource;

const MANIFEST: &str = "wavesprig-setup.manifest";

fn main() -> std::io::Result<()> {
    println!("cargo::rerun-if-changed={MANIFEST}");
    WindowsResource::new()
        .set_manifest_file(MANIFEST)
        .set("ProductName", "WaveSprig")
        .set("FileDescription", "WaveSprig Setup")
        .compile()
}
