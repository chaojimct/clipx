//! 把图标与版本信息编进 clipx.exe。
//!
//! 背景（2026-12-28 用户报「安装后根本没有图标」）：仓库里早有
//! `crates/clipx-app/app.rc`（`1 ICON "assets/clipboard.ico"`，v0.6 时代的 WPF 图标），
//! 但当年负责编译它的 build 脚本在后续重构里被删掉了 —— `app.rc` 从此成了孤儿文件，
//! 没人再把它编进二进制。结果：
//!   * exe 没有图标资源 → 资源管理器 / Windows 搜索 / 任务栏全是系统空白图标；
//!   * exe 没有 VERSIONINFO → 文件属性里「文件说明 / 产品名称 / 版本」全空。
//!
//! 这里按 `CARGO_PKG_VERSION` **生成** `.rc`（图标走 `app.rc` 同一条 `1 ICON` 语义，
//! 保证 id 一致）再交给 `embed-resource` 编译（workspace 里已有该依赖，不新增 crate）。
//! 生成而不写死版本号，是为了 exe 版本永远跟 Cargo.toml 一致。

use std::env;
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=assets/clipboard.ico");
    println!("cargo:rerun-if-changed=app.rc");
    println!("cargo:rerun-if-changed=build.rs");

    #[cfg(windows)]
    {
        let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
        // .rc 里反斜杠是转义符（`\t` 变 TAB、`\a` 变响铃），路径一律换正斜杠，
        // 否则 rc.exe 报 `error RC2135 : file not found`。
        let ico = manifest
            .join("assets")
            .join("clipboard.ico")
            .display()
            .to_string()
            .replace('\\', "/");
        let version = env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.0.0".to_string());
        let (a, b, c, d) = four_part(&version);
        let rc = format!(
            r#"// 由 build.rs 生成，勿手改（模板见 crates/clipx-app/build.rs）
1 ICON "{ico}"

1 VERSIONINFO
FILEVERSION {a},{b},{c},{d}
PRODUCTVERSION {a},{b},{c},{d}
FILEFLAGSMASK 0x3fL
FILEFLAGS 0x0L
FILEOS 0x40004L
FILETYPE 0x1L
FILESUBTYPE 0x0L
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904b0"
    BEGIN
      VALUE "CompanyName", "clipx"
      VALUE "FileDescription", "clipx - clipboard history & quick paste"
      VALUE "FileVersion", "{version}"
      VALUE "InternalName", "clipx"
      VALUE "LegalCopyright", "MIT License"
      VALUE "OriginalFilename", "clipx.exe"
      VALUE "ProductName", "clipx"
      VALUE "ProductVersion", "{version}"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x409, 1200
  END
END
"#,
            ico = ico,
            a = a,
            b = b,
            c = c,
            d = d,
            version = version,
        );
        let out = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR")).join("clipx.rc");
        std::fs::write(&out, rc).expect("写生成的 clipx.rc");
        // 这个结果 `#[must_use]`：忽略它就会出现「构建成功但 exe 没图标」的静默失败
        // ——本文件存在的意义就是修那个坑，所以这里让失败必须炸出来，缺编译器也要吼一声。
        match embed_resource::compile(&out, embed_resource::NONE) {
            embed_resource::CompilationResult::Ok
            | embed_resource::CompilationResult::NotWindows => {}
            embed_resource::CompilationResult::NotAttempted(why) => {
                println!("cargo:warning=exe 图标 / VERSIONINFO 未嵌入：{why}");
            }
            embed_resource::CompilationResult::Failed(why) => {
                panic!("exe 图标 / VERSIONINFO 编译失败：{why}");
            }
        }
    }
}

/// `0.16.2` → (0, 16, 2, 0)；预发布后缀（`-dev`）与非数字段一律按 0 记，
/// 因为 Windows 文件版本只能是四段数字。
#[cfg_attr(not(windows), allow(dead_code))]
fn four_part(v: &str) -> (u16, u16, u16, u16) {
    let core = v.split(['-', '+']).next().unwrap_or(v);
    let mut it = core.split('.').map(|s| s.trim().parse::<u16>().unwrap_or(0));
    (
        it.next().unwrap_or(0),
        it.next().unwrap_or(0),
        it.next().unwrap_or(0),
        it.next().unwrap_or(0),
    )
}

#[cfg(test)]
mod tests {
    use super::four_part;

    #[test]
    fn version_becomes_four_numbers() {
        assert_eq!(four_part("0.16.2"), (0, 16, 2, 0));
        assert_eq!(four_part("1.2.3.4"), (1, 2, 3, 4));
        assert_eq!(four_part("0.16.1-dev"), (0, 16, 1, 0));
        assert_eq!(four_part("garbage"), (0, 0, 0, 0));
    }
}
// 版本号变更时强制重跑本脚本（生成 rc 里的 VERSIONINFO 依赖 CARGO_PKG_VERSION）。
// marker: force-rebuild-on-version-bump (bumped in v0.16.9)
