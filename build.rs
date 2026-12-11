use std::{
    env, fs,
    path::{Path, PathBuf},
};

fn copy_tree(src: &Path, dest: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dest)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let path = entry.path();
        let target = dest.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_tree(&path, &target)?;
        } else {
            fs::copy(path, target)?;
        }
    }
    Ok(())
}

fn main() {
    let target = env::var("TARGET").unwrap();
    let platform = match target.as_str() {
        "x86_64-apple-darwin" | "aarch64-apple-darwin" => "macos-universal",
        "x86_64-unknown-linux-gnu" => "linux-x86_64",
        "x86_64-pc-windows-msvc" => "windows-x86_64",
        _ => panic!("CTP 6.7.13 has no supported vendor runtime for {target}"),
    };
    let source = PathBuf::from("vendor/ctp/6.7.13").join(platform);
    println!("cargo:rerun-if-changed={}", source.display());
    let staged = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("6.7.13");
    if staged.exists() {
        fs::remove_dir_all(&staged).expect("clear staged CTP files");
    }
    copy_tree(&source, &staged)
        .unwrap_or_else(|e| panic!("cannot bundle {}: {e}", source.display()));
}
