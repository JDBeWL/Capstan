//! 把 workspace 的产品版本烘焙成 `CAPSTAN_PRODUCT_VERSION`，供 `THEME_HOST_COMPAT` 使用。
//!
//! 主题包清单里的 `min_capstan_version` 要和真实宿主比，硬编码一个常量迟早会忘记随发版同步，
//! 而版本对不上时报错指向主题包本身，很难查回这里。解析逻辑与 `capstan-app/build.rs` 保持一致，
//! 两处都读 `[workspace.metadata.product] version`。

use std::path::Path;

fn main() {
    // 产品版本改了要重跑，否则基线会停在旧值上。
    println!("cargo:rerun-if-changed=../../Cargo.toml");

    println!(
        "cargo:rustc-env=CAPSTAN_PRODUCT_VERSION={}",
        product_version()
    );
}

/// 读 workspace 根 `Cargo.toml` 里的产品版本。
fn product_version() -> String {
    let Some(manifest_dir) = std::env::var_os("CARGO_MANIFEST_DIR") else {
        panic!("CARGO_MANIFEST_DIR 未设置，无法定位 workspace 根 Cargo.toml");
    };
    // CARGO_MANIFEST_DIR 是 crates/capstan-theme，上两级才是仓库根。
    let root = Path::new(&manifest_dir).join("../..").join("Cargo.toml");
    let text = match std::fs::read_to_string(&root) {
        Ok(text) => text,
        Err(err) => panic!("读不到 {}：{err}", root.display()),
    };
    let doc: toml::Value = match toml::from_str(&text) {
        Ok(doc) => doc,
        Err(err) => panic!("{} 解析失败：{err}", root.display()),
    };

    doc.get("workspace")
        .and_then(|workspace| workspace.get("metadata"))
        .and_then(|metadata| metadata.get("product"))
        .and_then(|product| product.get("version"))
        .and_then(toml::Value::as_str)
        .unwrap_or_else(|| {
            panic!(
                "{} 缺少 [workspace.metadata.product] version",
                root.display()
            )
        })
        .to_owned()
}
