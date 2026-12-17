use winresource::WindowsResource;

const ICON: &str = "../../assets/icon.ico";
const MANIFEST: &str = "wavesprig.manifest";

fn main() -> std::io::Result<()> {
    println!("cargo::rerun-if-changed={ICON}");
    println!("cargo::rerun-if-changed={MANIFEST}");
    WindowsResource::new()
        .set_icon(ICON)
        .set_manifest_file(MANIFEST)
        .set("ProductName", "WaveSprig")
        .set("FileDescription", "WaveSprig")
        .compile()
}
