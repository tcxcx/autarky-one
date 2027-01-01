use rand_core::{OsRng, RngCore};
use std::io::{self, Write};
use std::path::Path;

const HEX: [char; 16] = [
    '0', '1', '2', '3', '4', '5', '6', '7', '8', '9', 'a', 'b', 'c', 'd', 'e', 'f',
];

pub fn ensure_private_dir(dir: &Path) -> Result<(), io::Error> {
    match std::fs::symlink_metadata(dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("refusing to use symlinked dir {}", dir.display()),
                ));
            }
            if !meta.is_dir() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("path is not a directory: {}", dir.display()),
                ));
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            let mut builder = std::fs::DirBuilder::new();
            builder.recursive(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            builder.create(dir)?;
        }
        Err(err) => return Err(err),
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }

    Ok(())
}

pub fn atomic_write_private(path: &Path, bytes: &[u8]) -> Result<(), io::Error> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    ensure_private_dir(parent)?;

    if let Ok(meta) = std::fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("refusing to overwrite symlink {}", path.display()),
            ));
        }
    }

    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("autarky-file");
    let tmp_path = parent.join(random_temp_name(file_name));

    let mut open_opts = std::fs::OpenOptions::new();
    open_opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open_opts.mode(0o600);
    }

    let mut file = open_opts.open(&tmp_path)?;
    let write_res = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    if let Err(err) = write_res {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(err);
    }
    if let Err(err) = std::fs::rename(&tmp_path, path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(err);
    }
    Ok(())
}

fn random_temp_name(prefix: &str) -> String {
    let mut buf = [0u8; 16];
    OsRng.fill_bytes(&mut buf);
    let mut out = String::with_capacity(prefix.len() + 38);
    out.push('.');
    out.push_str(prefix);
    out.push('.');
    for byte in buf {
        out.push(HEX[(byte >> 4) as usize]);
        out.push(HEX[(byte & 0x0f) as usize]);
    }
    out.push_str(".tmp");
    out
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn temp_base(label: &str) -> std::path::PathBuf {
        let mut nonce = [0u8; 4];
        OsRng.fill_bytes(&mut nonce);
        let id = u32::from_le_bytes(nonce);
        std::env::temp_dir().join(format!("autarky-fs-util-{label}-{}-{id:08x}", std::process::id()))
    }

    #[test]
    fn ensure_private_dir_creates_0700_tightens_existing_and_rejects_symlink() {
        let base = temp_base("dir");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).expect("create base");

        let created = base.join("private");
        ensure_private_dir(&created).expect("create private dir");
        let mode = std::fs::metadata(&created).expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);

        let loose = base.join("loose");
        std::fs::create_dir(&loose).expect("create loose dir");
        std::fs::set_permissions(&loose, std::fs::Permissions::from_mode(0o755))
            .expect("chmod 0755");
        ensure_private_dir(&loose).expect("tighten dir");
        let tightened = std::fs::metadata(&loose).expect("meta").permissions().mode() & 0o777;
        assert_eq!(tightened, 0o700);

        let link = base.join("sym");
        std::os::unix::fs::symlink(&created, &link).expect("plant symlink");
        assert!(ensure_private_dir(&link).is_err());

        let file_path = base.join("regular");
        std::fs::write(&file_path, b"x").expect("write regular file");
        assert!(ensure_private_dir(&file_path).is_err());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn atomic_write_private_enforces_0600_and_ignores_planted_tmp_symlink() {
        let base = temp_base("file");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).expect("create base");

        let target_dir = base.join("state");
        let target = target_dir.join("secret.seed");
        let victim = base.join("victim.txt");
        std::fs::write(&victim, b"untouched").expect("write victim");

        atomic_write_private(&target, b"payload-v1").expect("first write");
        let dir_mode = std::fs::metadata(&target_dir).expect("dir meta").permissions().mode() & 0o777;
        let file_mode = std::fs::metadata(&target).expect("file meta").permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700);
        assert_eq!(file_mode, 0o600);
        assert_eq!(std::fs::read(&target).expect("read target"), b"payload-v1");

        let planted_tmp = target_dir.join("secret.seed.tmp");
        std::os::unix::fs::symlink(&victim, &planted_tmp).expect("plant tmp symlink");
        atomic_write_private(&target, b"payload-v2").expect("second write");
        assert_eq!(std::fs::read(&victim).expect("read victim"), b"untouched");
        assert_eq!(std::fs::read(&target).expect("read target v2"), b"payload-v2");

        let symlink_target = target_dir.join("link-target");
        std::os::unix::fs::symlink(&victim, &symlink_target).expect("plant target symlink");
        assert!(atomic_write_private(&symlink_target, b"overwrite").is_err());
        assert_eq!(std::fs::read(&victim).expect("victim still untouched"), b"untouched");

        let _ = std::fs::remove_dir_all(&base);
    }
}
