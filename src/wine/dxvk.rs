//! 仅管理启动器使用的 DLL，校验清单随发布包一起固定。
use super::{WineError, WineTool};
use crate::config::{DxvkProvider, DxvkSettings};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    process::Command,
};
use tempfile::NamedTempFile;

#[derive(Clone, Copy)]
struct Release {
    name: &'static str,
    url: &'static str,
    sha256: &'static str,
    manifest: &'static str,
}

impl DxvkSettings {
    fn release(&self) -> Result<Release, WineError> {
        self.validate().map_err(WineError::Dxvk)?;
        Ok(match self.provider {
            DxvkProvider::Async if cfg!(target_os = "macos") => Release {
                name: "dxvk-macOS-async-v1.10.3-20230507-repack",
                url: "https://s3.ffxiv.wang/xlcore/deps/dxvk/osx/dxvk-macOS-async-v1.10.3-20230507-repack.tar.gz",
                sha256: "acd1520ad105d8ef124a09c8e11a259a5dc8bdc565ad18e0e52693f9807b2477",
                manifest: include_str!("dxvk-macOS-async-v1.10.3-20230507-repack.sha256"),
            },
            DxvkProvider::Async => Release {
                name: "dxvk-async-1.10.1",
                url: "https://s3.ffxiv.wang/xlcore/deps/dxvk/linux/dxvk-async-1.10.1.tar.gz",
                sha256: "7b375028d8d37abc5b33367e633ec284ba9385bb6fcde11fee6177ea65d458c0",
                manifest: include_str!("dxvk-async-1.10.1.sha256"),
            },
            DxvkProvider::Gplasync => Release {
                name: "dxvk-gplasync-v3.0-1",
                url: "https://gitlab.com/Ph42oN/dxvk-gplasync/-/raw/main/releases/dxvk-gplasync-v3.0-1.tar.gz",
                sha256: "f3d13925baa8124a3b0a6b7cd46ff57e9204426beb42f243dcc17267f7c2c0dc",
                manifest: include_str!("dxvk-gplasync-v3.0-1.sha256"),
            },
            DxvkProvider::Upstream => Release {
                name: "dxvk-3.0",
                url: "https://github.com/doitsujin/dxvk/releases/download/v3.0/dxvk-3.0.tar.gz",
                sha256: "7dd3243fe1b260a0e9b0b9e49d672ae32e3398bee18c97e7e8569d0ef0eca92d",
                manifest: include_str!("dxvk-3.0.sha256"),
            },
        })
    }
}

impl WineTool {
    pub async fn ensure_dxvk(
        &self,
        settings: &DxvkSettings,
        step: impl Fn(&str) + Clone + Send + 'static,
    ) -> Result<(), WineError> {
        let release = settings.release()?;
        step(&format!("校验 prefix 中的 DLL（{}）", release.name));
        let report = step.clone();
        let prefix = self.prefix_path.clone();
        let pending = crate::blocking::run(move || {
            let root = Self::tools_dir()?.join("dxvk");
            fs::create_dir_all(&root)?;
            let lock = fs::File::create(root.join(".install.lock"))?;
            lock.try_lock()
                .map_err(|e| WineError::Dxvk(format!("安装锁不可用: {e}")))?;
            tracing::info!(release = release.name, prefix = %prefix.display(), "checking DXVK");
            if release.prepare(&root, &prefix, &report)? {
                return Ok::<_, WineError>(None);
            }
            Ok(Some((root, prefix, lock)))
        })
        .await??;
        let Some((root, prefix, lock)) = pending else {
            return Ok(());
        };

        step(&format!("下载 {}", release.name));
        tracing::info!(url = release.url, "downloading DXVK");
        let download_error = |e: reqwest::Error| WineError::Download(e.to_string());
        let mut response = reqwest::Client::new()
            .get(release.url)
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(download_error)?;
        let mut archive = Vec::new();
        #[cfg(not(target_arch = "wasm32"))]
        while let Some(chunk) = response.chunk().await.map_err(download_error)? {
            if archive.len().saturating_add(chunk.len()) > 64 * 1024 * 1024 {
                return Err(WineError::Download("DXVK archive exceeds 64 MiB".into()));
            }
            archive.extend_from_slice(&chunk);
        }
        #[cfg(target_arch = "wasm32")]
        archive.extend_from_slice(&response.bytes().await.map_err(download_error)?);
        crate::blocking::run(move || {
            let _lock = lock;
            step("校验并解压 DXVK 发布包");
            release.unpack(&root, &archive)?;
            step("部署 DXVK 到 Wine prefix");
            release.install(&root, &prefix)
        })
        .await?
    }
}

fn matches_hash(path: &Path, expected: &str) -> bool {
    let Ok(mut file) = fs::File::open(path) else {
        return false;
    };
    let mut hash = Sha256::new();
    io::copy(&mut file, &mut hash).is_ok() && format!("{:x}", hash.finalize()) == expected
}

fn destination(prefix: &Path, relative: &str) -> PathBuf {
    let (arch, name) = relative.split_once('/').unwrap();
    let dir = if arch == "x64" {
        "system32"
    } else {
        "syswow64"
    };
    prefix.join("drive_c/windows").join(dir).join(name)
}

impl Release {
    fn files(self) -> impl Iterator<Item = (&'static str, &'static str)> {
        self.manifest
            .lines()
            .map(|line| line.split_once("  ").unwrap())
    }

    /// 返回 false 表示本地缺包，交回异步层下载。
    fn prepare(self, root: &Path, prefix: &Path, step: &dyn Fn(&str)) -> Result<bool, WineError> {
        if self
            .files()
            .all(|(hash, path)| matches_hash(&destination(prefix, path), hash))
        {
            self.mark(prefix)?;
            tracing::info!("DXVK 文件校验通过，复用已安装版本");
            return Ok(true);
        }
        step("检查本地 DXVK 缓存");
        if !self
            .files()
            .all(|(hash, path)| matches_hash(&root.join(self.name).join(path), hash))
        {
            return Ok(false);
        }
        step("从缓存部署 DXVK 到 Wine prefix");
        self.install(root, prefix)?;
        Ok(true)
    }

    fn unpack(self, root: &Path, archive: &[u8]) -> Result<(), WineError> {
        if format!("{:x}", Sha256::digest(archive)) != self.sha256 {
            return Err(WineError::Extract(format!(
                "{} SHA-256 mismatch",
                self.name
            )));
        }
        let staging = tempfile::tempdir_in(root)?;
        let tar = staging.path().join("archive.tar.gz");
        fs::write(&tar, archive)?;
        let status = Command::new("tar")
            .arg("-xzf")
            .arg(tar)
            .arg("-C")
            .arg(staging.path())
            .status()?;
        let extracted = staging.path().join(self.name);
        if !status.success()
            || !self
                .files()
                .all(|(hash, path)| matches_hash(&extracted.join(path), hash))
        {
            return Err(WineError::Extract(format!("{} invalid DLLs", self.name)));
        }
        let cache = root.join(self.name);
        if cache.try_exists()? {
            fs::rename(&cache, staging.path().join("previous"))?;
        }
        fs::rename(extracted, cache)?;
        Ok(())
    }

    fn install(self, root: &Path, prefix: &Path) -> Result<(), WineError> {
        tracing::info!(release = self.name, "installing DXVK");
        // 先备齐并校验所有文件，再逐个原子替换，避免写穿 Wine 的符号链接。
        let mut staged = Vec::new();
        for (hash, path) in self.files() {
            let target = destination(prefix, path);
            let dir = target.parent().unwrap();
            fs::create_dir_all(dir)?;
            let tmp = NamedTempFile::new_in(dir)?;
            fs::copy(root.join(self.name).join(path), tmp.path())?;
            if !matches_hash(tmp.path(), hash) {
                return Err(WineError::Dxvk(format!("{path} SHA-256 mismatch")));
            }
            staged.push((tmp, target));
        }
        for (tmp, target) in staged {
            tmp.persist(target).map_err(|e| e.error)?;
        }
        self.mark(prefix)
    }

    fn mark(self, prefix: &Path) -> Result<(), WineError> {
        let marker = prefix.join(".dxvk-installed");
        if fs::read_to_string(&marker).is_ok_and(|s| s.trim() == self.name) {
            return Ok(());
        }
        let mut tmp = NamedTempFile::new_in(prefix)?;
        writeln!(tmp, "{}", self.name)?;
        tmp.persist(marker).map_err(|e| e.error)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: Release = Release {
        name: "fixture",
        url: "",
        sha256: "",
        // SHA-256("abc")
        manifest: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad  x64/d3d11.dll\nba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad  x32/dxgi.dll\n",
    };

    #[test]
    fn repairs_overwritten_dll_and_marker_without_network() {
        let cache = tempfile::tempdir().unwrap();
        let prefix = tempfile::tempdir().unwrap();
        let (root, prefix) = (cache.path(), prefix.path());
        for (_, relative) in FIXTURE.files() {
            let file = root.join(FIXTURE.name).join(relative);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, "abc").unwrap();
        }
        let steps = std::cell::RefCell::new(Vec::new());
        let report = |label: &str| steps.borrow_mut().push(label.to_owned());
        assert!(FIXTURE.prepare(root, prefix, &report).unwrap());
        assert_eq!(
            steps.take(),
            ["检查本地 DXVK 缓存", "从缓存部署 DXVK 到 Wine prefix"]
        );
        let x32 = prefix.join("drive_c/windows/syswow64/dxgi.dll");
        let x64 = prefix.join("drive_c/windows/system32/d3d11.dll");
        assert_eq!(fs::read(&x64).unwrap(), b"abc");
        fs::write(&x32, "builtin").unwrap();
        assert!(FIXTURE.prepare(root, prefix, &|_| {}).unwrap());
        assert_eq!(fs::read(&x32).unwrap(), b"abc");
        let marker = prefix.join(".dxvk-installed");
        fs::write(&marker, "old").unwrap();
        fs::remove_dir_all(root.join(FIXTURE.name)).unwrap();
        assert!(FIXTURE.prepare(root, prefix, &report).unwrap());
        assert!(steps.take().is_empty());
        assert_eq!(fs::read_to_string(marker).unwrap(), "fixture\n");
    }

    #[test]
    fn corrupt_cache_and_bad_download_preserve_existing_install() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let prefix = root.join("prefix");
        let cache = root.join(FIXTURE.name);
        fs::create_dir_all(cache.join("x64")).unwrap();
        fs::create_dir_all(cache.join("x32")).unwrap();
        fs::write(cache.join("x64/d3d11.dll"), "abc").unwrap();
        fs::write(cache.join("x32/dxgi.dll"), "bad").unwrap();
        let target = destination(&prefix, "x64/d3d11.dll");
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::write(&target, "old").unwrap();
        assert!(!FIXTURE.prepare(root, &prefix, &|_| {}).unwrap());
        assert!(FIXTURE.unpack(root, b"bad").is_err());
        assert!(FIXTURE.install(root, &prefix).is_err());
        assert_eq!(fs::read(target).unwrap(), b"old");
        assert!(!prefix.join(".dxvk-installed").exists());
    }

    #[test]
    fn legacy_config_and_invalid_version() {
        let mut settings: DxvkSettings = toml::from_str("enabled = true").unwrap();
        assert_eq!(settings.provider, DxvkProvider::Async);
        assert!(settings.release().is_ok());
        settings.version = Some("../other".into());
        assert!(settings.release().is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "set DXVK_ARCHIVES to a directory containing the three Linux release archives"]
    fn switch_real_releases_offline() {
        let archives = PathBuf::from(std::env::var_os("DXVK_ARCHIVES").unwrap());
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let prefix = root.join("prefix");
        for provider in [
            DxvkProvider::Async,
            DxvkProvider::Gplasync,
            DxvkProvider::Upstream,
            DxvkProvider::Async,
        ] {
            let release = DxvkSettings {
                provider,
                ..Default::default()
            }
            .release()
            .unwrap();
            if !root.join(release.name).exists() {
                let archive = fs::read(archives.join(format!("{}.tar.gz", release.name))).unwrap();
                release.unpack(root, &archive).unwrap();
            }
            assert!(release.prepare(root, &prefix, &|_| {}).unwrap());
            assert_eq!(
                fs::read_to_string(prefix.join(".dxvk-installed"))
                    .unwrap()
                    .trim(),
                release.name
            );
            assert!(
                release
                    .files()
                    .all(|(hash, path)| matches_hash(&destination(&prefix, path), hash))
            );
        }
    }
}
