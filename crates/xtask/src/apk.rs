use crate::*;
use std::fs;
use std::io::Write;
use zip::write::SimpleFileOptions;

const MIN_SDK: u32 = 26;
const TARGET_SDK: u32 = 35;
const LIB: &str = "libwificam.so";

struct Abi {
    name: &'static str,
    /// Цель Rust.
    target: &'static str,
    /// Префикс компилятора NDK.
    clang: &'static str,
}

const ABIS: [Abi; 3] = [
    Abi { name: "arm64-v8a", target: "aarch64-linux-android", clang: "aarch64-linux-android" },
    Abi { name: "armeabi-v7a", target: "armv7-linux-androideabi", clang: "armv7a-linux-androideabi" },
    Abi { name: "x86_64", target: "x86_64-linux-android", clang: "x86_64-linux-android" },
];

pub fn run(args: &[String]) -> Result<()> {
    let mut release = false;
    let mut abis: Vec<&Abi> = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--release" => release = true,
            "--abi" => {
                let name = it.next().ok_or("--abi: не указано значение")?;
                abis.push(ABIS.iter().find(|a| a.name == name).ok_or(format!("неизвестный ABI: {name}"))?);
            }
            _ => return Err(format!("неизвестный параметр: {a}")),
        }
    }
    if abis.is_empty() {
        abis = ABIS.iter().collect();
    }

    let sdk = find_sdk()?;
    let tools = newest(&sdk.join("build-tools"), |d| d.join(exe("aapt2")).is_file())
        .ok_or("в Android SDK нет build-tools")?;
    let android_jar = newest(&sdk.join("platforms"), |d| d.join("android.jar").is_file())
        .ok_or("в Android SDK нет platforms/android-NN")?
        .join("android.jar");
    let toolchain = find_toolchain(&sdk)?;

    let work = target_dir().join("apk");
    create_dir(&work)?;
    let unsigned = work.join("unsigned.apk");
    let aligned = work.join("aligned.apk");

    let mut files = vec![("classes.dex".to_owned(), build_dex(&tools, &android_jar, &work)?)];
    for abi in &abis {
        println!("[{}]", abi.name);
        files.push((format!("lib/{}/{LIB}", abi.name), build_lib(abi, &toolchain, release)?));
    }

    let resources = work.join("resources.zip");
    exec(
        Command::new(tools.join(exe("aapt2")))
            .args(["compile", "--dir"])
            .arg(root().join("crates/android/res"))
            .arg("-o")
            .arg(&resources),
    )?;
    let version = env!("CARGO_PKG_VERSION");
    let mut link = Command::new(tools.join(exe("aapt2")));
    link.arg("link")
        .arg("-o")
        .arg(&unsigned)
        .arg("-I")
        .arg(&android_jar)
        .arg("--manifest")
        .arg(root().join("crates/android/AndroidManifest.xml"))
        .args(["--min-sdk-version", &MIN_SDK.to_string()])
        .args(["--target-sdk-version", &TARGET_SDK.to_string()])
        .args(["--version-code", &version_code(version)?.to_string()])
        .args(["--version-name", version])
        .arg(&resources);
    if !release {
        link.arg("--debug-mode");
    }
    exec(&mut link)?;
    add_files(&unsigned, &files)?;
    // страницы по 16 КБ обязательны для новых устройств
    exec(
        Command::new(tools.join(exe("zipalign"))).args(["-f", "-P", "16", "4"]).arg(&unsigned).arg(&aligned),
    )?;

    let dist = root().join("dist");
    create_dir(&dist)?;
    let out = dist.join(match release {
        true => format!("WiFiCam-{version}-android.apk"),
        false => "WiFiCam-android.apk".into(),
    });
    sign(&tools, &aligned, &out, if release { release_key()? } else { debug_key()? })?;
    // apksigner кладёт рядом отдельный файл подписи v4, он нужен только для adb --incremental
    let _ = fs::remove_file(format!("{}.idsig", out.display()));
    println!("Готово: {}", out.display());
    Ok(())
}

fn exe(name: &str) -> String {
    format!("{name}{}", std::env::consts::EXE_SUFFIX)
}

fn env_dir(name: &str) -> Option<PathBuf> {
    std::env::var_os(name).map(PathBuf::from).filter(|p| p.is_dir())
}

fn home() -> PathBuf {
    std::env::home_dir().unwrap_or_default()
}

fn find_sdk() -> Result<PathBuf> {
    [env_dir("ANDROID_HOME"), env_dir("ANDROID_SDK_ROOT")]
        .into_iter()
        .flatten()
        .chain([
            home().join("Android/Sdk"),
            home().join("AppData/Local/Android/Sdk"),
            home().join("Library/Android/sdk"),
            PathBuf::from("C:\\Android\\sdk"),
        ])
        .find(|p| p.join("platforms").is_dir())
        .ok_or("Android SDK не найден: задайте ANDROID_HOME".into())
}

/// Подкаталог с наибольшей версией, подходящий под условие.
fn newest(dir: &Path, ok: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| ok(p))
        .max_by_key(|p| version_key(&p.file_name().unwrap_or_default().to_string_lossy()))
}

fn version_key(name: &str) -> Vec<u32> {
    name.split(|c: char| !c.is_ascii_digit()).filter_map(|s| s.parse().ok()).collect()
}

/// Каталог bin компилятора NDK.
fn find_toolchain(sdk: &Path) -> Result<PathBuf> {
    let host = match std::env::consts::OS {
        "windows" => "windows-x86_64",
        "macos" => "darwin-x86_64",
        _ => "linux-x86_64",
    };
    let bin = |ndk: &Path| ndk.join("toolchains/llvm/prebuilt").join(host).join("bin");
    env_dir("ANDROID_NDK_HOME")
        .or_else(|| newest(&sdk.join("ndk"), |d| bin(d).is_dir()))
        .map(|ndk| bin(&ndk))
        .filter(|b| b.is_dir())
        .ok_or("Android NDK не найден: установите его в SDK или задайте ANDROID_NDK_HOME".into())
}

fn build_lib(abi: &Abi, toolchain: &Path, release: bool) -> Result<PathBuf> {
    let script = if cfg!(windows) { ".cmd" } else { "" };
    let clang = toolchain.join(format!("{}{MIN_SDK}-clang{script}", abi.clang));
    let ar = toolchain.join(exe("llvm-ar"));
    let env = abi.target.replace('-', "_");
    let mut c = cargo();
    c.args(["build", "--package", "wificam-android", "--target", abi.target])
        .env(format!("CARGO_TARGET_{}_LINKER", env.to_uppercase()), &clang)
        .env(format!("CC_{env}"), &clang)
        .env(format!("AR_{env}"), &ar);
    if release {
        c.arg("--release");
    } else {
        // с отладочной информацией APK вырастает до десятков мегабайт
        c.env("CARGO_PROFILE_DEV_STRIP", "debuginfo");
        // эту сборку и ставят на телефон, а без оптимизации один кадр экрана рисуется треть секунды
        c.env("CARGO_PROFILE_DEV_OPT_LEVEL", "2");
    }
    exec(&mut c).map_err(|e| format!("{e}\nЕсли нет цели Rust: rustup target add {}", abi.target))?;
    Ok(target_dir().join(abi.target).join(if release { "release" } else { "debug" }).join(LIB))
}

/// Классы Java: служба, без которой Android не даёт работать в фоне, и окно с вопросом о звуке телефона.
fn build_dex(tools: &Path, android_jar: &Path, work: &Path) -> Result<PathBuf> {
    let classes = work.join("classes");
    let package = classes.join("com/wificam");
    let _ = fs::remove_dir_all(&classes);
    create_dir(&classes)?;
    let javac = match env_dir("JAVA_HOME") {
        Some(java) => java.join("bin").join(exe("javac")),
        None => "javac".into(),
    };
    let list = |dir: &Path, ext: &str| -> Result<Vec<PathBuf>> {
        let entries = fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        Ok(entries.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == ext)).collect())
    };
    exec(
        Command::new(javac)
            .args(["-encoding", "UTF-8", "--release", "11", "-Xlint:-options", "-classpath"])
            .arg(android_jar)
            .arg("-d")
            .arg(&classes)
            .args(list(&root().join("crates/android/java/com/wificam"), "java")?),
    )?;
    exec(
        Command::new(tools.join(if cfg!(windows) { "d8.bat" } else { "d8" }))
            .args(["--release", "--min-api", &MIN_SDK.to_string(), "--lib"])
            .arg(android_jar)
            .arg("--output")
            .arg(work)
            .args(list(&package, "class")?),
    )?;
    Ok(work.join("classes.dex"))
}

fn add_files(apk: &Path, files: &[(String, PathBuf)]) -> Result<()> {
    let err = |e: &dyn std::fmt::Display| format!("{}: {e}", apk.display());
    let file = fs::File::options().read(true).write(true).open(apk).map_err(|e| err(&e))?;
    let mut zip = zip::ZipWriter::new_append(file).map_err(|e| err(&e))?;
    let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for (name, path) in files {
        let data = fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        zip.start_file(name.as_str(), options).map_err(|e| err(&e))?;
        zip.write_all(&data).map_err(|e| err(&e))?;
    }
    zip.finish().map(drop).map_err(|e| err(&e))
}

/// 2.1.3 → 20103: растёт вместе с версией и больше кодов версий 1.x.
fn version_code(version: &str) -> Result<u32> {
    match version_key(version)[..] {
        [major, minor, patch] if minor < 100 && patch < 100 => Ok(major * 10_000 + minor * 100 + patch),
        _ => Err(format!("неподходящая версия: {version}")),
    }
}

struct Key {
    store: PathBuf,
    store_password: String,
    alias: String,
    key_password: String,
}

/// Ключ релиза — тот же android/keystore.properties, что и у версии 1.x.
fn release_key() -> Result<Key> {
    let dir = root().join("android");
    let path = dir.join("keystore.properties");
    let text = fs::read_to_string(&path)
        .map_err(|e| format!("для релизной сборки нужен {}: {e}", path.display()))?;
    let get = |name: &str| property(&text, name).ok_or(format!("{}: нет {name}", path.display()));
    Ok(Key {
        store: dir.join(get("storeFile")?),
        store_password: get("storePassword")?,
        alias: get("keyAlias")?,
        key_password: get("keyPassword")?,
    })
}

/// Значение из файла .properties: `\x` означает символ x (так записаны пути Windows).
fn property(text: &str, name: &str) -> Option<String> {
    let line = text.lines().find_map(|l| {
        let (key, value) = l.trim_start().split_once('=')?;
        (key.trim_end() == name).then_some(value.trim_start())
    })?;
    let mut out = String::new();
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        out.extend(if c == '\\' { chars.next() } else { Some(c) });
    }
    Some(out)
}

/// Стандартный отладочный ключ Android; при первом запуске создаётся.
fn debug_key() -> Result<Key> {
    let store = home().join(".android/debug.keystore");
    if !store.is_file() {
        create_dir(&home().join(".android"))?;
        let keytool = match env_dir("JAVA_HOME") {
            Some(java) => java.join("bin").join(exe("keytool")),
            None => "keytool".into(),
        };
        exec(
            Command::new(keytool)
                .args(["-genkeypair", "-keystore"])
                .arg(&store)
                .args(["-storepass", "android", "-keypass", "android", "-alias", "androiddebugkey"])
                .args(["-keyalg", "RSA", "-keysize", "2048", "-validity", "10950"])
                .args(["-dname", "CN=Android Debug,O=Android,C=US"]),
        )?;
    }
    Ok(Key {
        store,
        store_password: "android".into(),
        alias: "androiddebugkey".into(),
        key_password: "android".into(),
    })
}

fn sign(tools: &Path, input: &Path, output: &Path, key: Key) -> Result<()> {
    let script = if cfg!(windows) { "apksigner.bat" } else { "apksigner" };
    exec(
        // пароли — через окружение, чтобы их не было видно в списке процессов
        Command::new(tools.join(script))
            .args(["sign", "--ks"])
            .arg(&key.store)
            .args(["--ks-key-alias", &key.alias])
            .args(["--ks-pass", "env:WIFICAM_KS_PASS", "--key-pass", "env:WIFICAM_KEY_PASS"])
            .env("WIFICAM_KS_PASS", &key.store_password)
            .env("WIFICAM_KEY_PASS", &key.key_password)
            .arg("--out")
            .arg(output)
            .arg(input),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        assert!(version_key("android-37.0") > version_key("android-35"));
        assert!(version_key("9.0.0") < version_key("36.0.0"));
        assert_eq!(version_code("2.1.3"), Ok(20103));
        assert!(version_code("2.100.0").is_err());
    }

    #[test]
    fn properties() {
        let text = "# c\nstoreFile = C\\:\\\\keys\\\\a.jks\nstorePassword=p=1\n";
        assert_eq!(property(text, "storeFile").as_deref(), Some("C:\\keys\\a.jks"));
        assert_eq!(property(text, "storePassword").as_deref(), Some("p=1"));
        assert_eq!(property(text, "keyAlias"), None);
    }
}
