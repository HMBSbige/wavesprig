//! 把 asInvoker 清单嵌入可执行文件：由链接器合并，无需资源编译器。

use std::env;
use std::path::PathBuf;

fn main() {
    let manifest =
        PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("cargo sets CARGO_MANIFEST_DIR"))
            .join("wavesprig-setup.manifest");
    println!("cargo::rerun-if-changed={}", manifest.display());
    if env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo::rustc-link-arg-bins=/MANIFEST:EMBED");
        println!(
            "cargo::rustc-link-arg-bins=/MANIFESTINPUT:{}",
            manifest.display()
        );
        // 执行级别只来自清单文件。
        println!("cargo::rustc-link-arg-bins=/MANIFESTUAC:NO");
    }
}
