use crate::*;

const TARGET: &str = "x86_64-unknown-linux-gnu";

/// Одна программа: FFmpeg и приложение для телефона внутри, остальное делает она сама.
pub fn run(args: &[String]) -> Result<()> {
    if !args.is_empty() {
        return Err("у linux нет параметров".into());
    }
    let mut c = cargo();
    c.args(["build", "--release", "--package", "wificam"]);
    c.env("WIFICAM_APK", find_apk()?).env("WIFICAM_FFMPEG_LIB", ffmpeg::build(TARGET)?);
    exec(&mut c)?;
    let out = root().join("dist/linux");
    reset_dir(&out, &["wificam", "LICENSE", LICENSES, APK])?;
    copy_replacing(&target_dir().join("release/wificam"), &out.join("wificam"))?;
    copy_licenses(&out)?;
    println!("Готово: {}", out.join("wificam").display());
    Ok(())
}

/// Запущенную программу нельзя перезаписать, но можно подменить.
fn copy_replacing(from: &Path, to: &Path) -> Result<()> {
    let tmp = to.with_extension("new");
    copy(from, &tmp)?;
    std::fs::rename(&tmp, to).map_err(|e| format!("{}: {e}", to.display()))
}
