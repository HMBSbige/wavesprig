use winresource::WindowsResource;

const ICON: &str = "../../assets/icon.ico";

fn main() -> std::io::Result<()> {
    println!("cargo::rerun-if-changed={ICON}");
    WindowsResource::new()
        .set_icon(ICON)
        .set("ProductName", "WaveSprig")
        .set("FileDescription", "WaveSprig")
        .compile()
}
