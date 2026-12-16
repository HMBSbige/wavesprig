//! 导出表只来自 exports.def（PRIVATE：不进导入库）；不生成也不嵌入清单，
//! 否则受保护的音频进程拒绝加载。
use std::{env, path::PathBuf};

fn main() {
    let def =
        PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("cargo sets CARGO_MANIFEST_DIR"))
            .join("exports.def");
    println!("cargo::rerun-if-changed={}", def.display());
    if env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo::rustc-cdylib-link-arg=/DEF:{}", def.display());
        println!("cargo::rustc-cdylib-link-arg=/MANIFEST:NO");
    }
}
