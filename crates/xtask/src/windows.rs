use crate::*;

const VCAM: &str = "WiFiCamVirtualCam.dll";

pub fn run(args: &[String]) -> Result<()> {
    let target = match args {
        [] => "x86_64-pc-windows-gnu",
        [flag, t] if flag == "--target" => t,
        _ => return Err("ожидался только --target TARGET".into()),
    };
    if cfg!(windows) {
        // configure FFmpeg — сценарий sh
        println!("В Windows запускайте эту команду в MSYS2 (MINGW64).");
    }
    let apk = find_apk()?;
    let ffmpeg = ffmpeg::build(target)?;

    // без зависимости от Visual C++ Redistributable
    let flags = format!("CARGO_TARGET_{}_RUSTFLAGS", target.replace('-', "_").to_uppercase());
    let build = |package: &str| {
        let mut c = cargo();
        c.args(["build", "--release", "--target", target, "--package", package]);
        c.env(&flags, "-Ctarget-feature=+crt-static");
        c
    };
    let built = target_dir().join(target).join("release");
    exec(&mut build("wificam-vcam"))?;
    let mut app = build("wificam");
    app.env("WIFICAM_APK", apk).env("WIFICAM_FFMPEG_LIB", ffmpeg).env("WIFICAM_VCAM", built.join(VCAM));
    exec(&mut app)?;

    let out = root().join("dist/windows");
    let old = ["avcodec-62.dll", "avutil-60.dll", "swresample-6.dll"];
    reset_dir(&out, &[&old[..], &["WiFiCam.exe", VCAM, APK, "LICENSE", LICENSES]].concat())?;
    copy(&built.join("wificam.exe"), &out.join("WiFiCam.exe"))?;
    copy_licenses(&out)?;
    println!("Готово: {}", out.join("WiFiCam.exe").display());
    Ok(())
}
