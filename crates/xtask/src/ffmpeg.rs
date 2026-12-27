//! Собирает статический FFmpeg только с нужными декодерами: H.264, H.265, VP9, AV1 (dav1d) и AAC.
//! Получается несколько мегабайт вместо 120, и рядом с программой не нужны библиотеки.
//!
//! Нужны компилятор C, make, nasm, pkg-config, curl, tar и Python 3 (meson ставится в target).

use crate::*;
use std::fs;

struct Source {
    name: &'static str,
    url: &'static str,
    sha256: &'static str,
}

const DAV1D: Source = Source {
    name: "dav1d-1.6.0",
    url: "https://downloads.videolan.org/pub/videolan/dav1d/1.6.0/dav1d-1.6.0.tar.xz",
    sha256: "bf6e056c1260cd0de03bacc41a49c738809750c7c3544ec2629070dc512562b7",
};
const FFMPEG: Source = Source {
    name: "ffmpeg-9.1",
    url: "https://ffmpeg.org/releases/ffmpeg-9.1.tar.xz",
    sha256: "1a4d394ae63d190a526cd052eb4415c156b5c5e2df37efab41a7de0b8fde2433",
};
/// Меняется вместе с параметрами сборки, чтобы готовые библиотеки пересобрались.
const REVISION: &str = "2";

impl Source {
    /// Скачивает и распаковывает исходники; возвращает их каталог.
    fn fetch(&self, work: &Path) -> Result<PathBuf> {
        let cache = root().join("third_party/src");
        create_dir(&cache)?;
        let archive = cache.join(format!("{}.tar.xz", self.name));
        if self.verify(&archive).is_err() {
            println!("Скачиваю {}…", self.name);
            // -C -: прерванная загрузка продолжается
            exec(
                Command::new("curl")
                    .args([
                        "-fL",
                        "--no-progress-meter",
                        "--connect-timeout",
                        "20",
                        "--retry",
                        "3",
                        "-C",
                        "-",
                    ])
                    .arg("-o")
                    .arg(&archive)
                    .arg(self.url),
            )?;
            self.verify(&archive)?;
        }
        let dir = work.join(self.name);
        if dir.exists() {
            fs::remove_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        exec(Command::new("tar").arg("-xf").arg(&archive).arg("-C").arg(work))?;
        Ok(dir)
    }

    fn verify(&self, archive: &Path) -> Result<()> {
        let out = Command::new("sha256sum").arg(archive).output().map_err(|e| format!("sha256sum: {e}"))?;
        if out.status.success() && out.stdout.starts_with(self.sha256.as_bytes()) {
            Ok(())
        } else {
            Err(format!("{}: неверная контрольная сумма — удалите файл и повторите", archive.display()))
        }
    }
}

/// Команды компилятора C для цели.
struct Tools {
    cc: Vec<String>,
    ar: Vec<String>,
}

fn exists(program: &str) -> bool {
    Command::new(program).arg("--version").output().is_ok_and(|o| o.status.success())
}

impl Tools {
    fn find(target: &str) -> Result<Self> {
        let words = |s: &str| s.split(' ').map(str::to_owned).collect();
        if !target.contains("windows") {
            return Ok(Self { cc: words("cc"), ar: words("ar") });
        }
        if exists("x86_64-w64-mingw32-gcc") {
            return Ok(Self { cc: words("x86_64-w64-mingw32-gcc"), ar: words("x86_64-w64-mingw32-ar") });
        }
        if Command::new("zig").arg("version").output().is_ok_and(|o| o.status.success()) {
            return Ok(Self {
                cc: words("zig cc -target x86_64-windows-gnu -fno-sanitize=undefined"),
                ar: words("zig ar"),
            });
        }
        Err("для Windows нужен компилятор mingw-w64-gcc или zig".into())
    }
}

/// Каталог со статическими библиотеками для цели; собирает их при первом вызове.
pub fn build(target: &str) -> Result<PathBuf> {
    let prefix = root().join("third_party/ffmpeg-static").join(target);
    let stamp = prefix.join("stamp");
    let version = format!("{} {} {REVISION}", FFMPEG.name, DAV1D.name);
    if fs::read_to_string(&stamp).is_ok_and(|s| s == version) {
        return Ok(prefix.join("lib"));
    }
    if !target.starts_with("x86_64-") {
        return Err(format!("сборка FFmpeg для {target} не поддерживается"));
    }
    println!("Собираю FFmpeg для {target} (один раз, около минуты)…");
    let tools = Tools::find(target)?;
    let work = root().join("target/ffmpeg-build").join(target);
    create_dir(&work)?;
    dav1d(&DAV1D.fetch(&work)?, &prefix, target, &tools)?;
    ffmpeg(&FFMPEG.fetch(&work)?, &prefix, target, &tools)?;
    fs::write(&stamp, version).map_err(|e| e.to_string())?;
    let _ = fs::remove_dir_all(&work);
    Ok(prefix.join("lib"))
}

/// Подробный вывод сборки — в файл: на экране нужна только ошибка.
fn logged(cmd: &mut Command, log: &Path) -> Result<()> {
    let file = fs::File::create(log).map_err(|e| format!("{}: {e}", log.display()))?;
    let err = file.try_clone().map_err(|e| e.to_string())?;
    exec(cmd.stdout(file).stderr(err)).map_err(|e| format!("{e}; подробности: {}", log.display()))
}

fn dav1d(src: &Path, prefix: &Path, target: &str, tools: &Tools) -> Result<()> {
    let bin = root().join("target/build-tools/bin");
    if !bin.join("meson").is_file() || !bin.join("ninja").is_file() {
        exec(Command::new("python3").args(["-m", "venv"]).arg(root().join("target/build-tools")))?;
        exec(Command::new(bin.join("pip")).args(["install", "-q", "meson", "ninja"]))?;
    }
    let mut path = vec![bin.clone()];
    path.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()));
    let path = std::env::join_paths(path).map_err(|e| e.to_string())?;

    let mut setup = Command::new(bin.join("meson"));
    setup
        .args(["setup", "build", "--buildtype=release", "--default-library=static", "--libdir=lib"])
        .args(["-Db_staticpic=true", "-Denable_tools=false", "-Denable_tests=false"])
        .arg(format!("--prefix={}", prefix.display()));
    if target.contains("windows") {
        let list = |v: &[String]| format!("['{}']", v.join("', '"));
        let cross = format!(
            "[binaries]\nc = {}\nar = {}\n[host_machine]\nsystem = 'windows'\ncpu_family = 'x86_64'\n\
             cpu = 'x86_64'\nendian = 'little'\n",
            list(&tools.cc),
            list(&tools.ar)
        );
        fs::write(src.join("cross.ini"), cross).map_err(|e| e.to_string())?;
        setup.arg("--cross-file=cross.ini");
    }
    logged(setup.env("PATH", &path).current_dir(src), &src.join("setup.log"))?;
    let mut install = Command::new(bin.join("meson"));
    install.args(["install", "-C", "build"]).env("PATH", &path).current_dir(src);
    logged(&mut install, &src.join("build.log"))
}

fn ffmpeg(src: &Path, prefix: &Path, target: &str, tools: &Tools) -> Result<()> {
    let mut c = Command::new("./configure");
    c.arg(format!("--prefix={}", prefix.display()))
        .arg(format!("--cc={}", tools.cc.join(" ")))
        .arg(format!("--ar={}", tools.ar.join(" ")))
        .args(["--enable-static", "--disable-shared", "--enable-pic"])
        .args(["--disable-autodetect", "--disable-programs", "--disable-doc", "--disable-network"])
        .args(["--disable-everything", "--disable-avformat", "--disable-avfilter", "--disable-avdevice"])
        .args(["--disable-swscale", "--disable-swresample"])
        .args(["--enable-libdav1d", "--enable-decoder=h264,hevc,vp9,libdav1d,aac"])
        .args(["--pkg-config=pkg-config", "--pkg-config-flags=--static"])
        // только наш dav1d, а не системный
        .env("PKG_CONFIG_LIBDIR", prefix.join("lib/pkgconfig"));
    if target.contains("windows") {
        c.args(["--enable-cross-compile", "--target-os=mingw32", "--arch=x86_64", "--nm=nm", "--strip=true"])
            .args(["--ranlib=true", "--disable-pthreads", "--enable-w32threads"])
            // с --disable-debug configure добавляет --pic-executable, а его не понимает zig
            .arg("--extra-cflags=-g0");
    } else {
        c.arg("--disable-debug");
    }
    logged(c.current_dir(src), &src.join("setup.log"))?;
    let jobs = std::thread::available_parallelism().map_or(4, |n| n.get());
    let mut make = Command::new("make");
    make.arg(format!("-j{jobs}")).arg("install").current_dir(src);
    logged(&mut make, &src.join("build.log"))
}
