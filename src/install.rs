use std::{fs, io::Write, path::Path};

use color_eyre::eyre::{Context, Result, bail};
use tempfile::NamedTempFile;

/// Refuse symlinks and directories even when replacement was approved.
pub fn exists(destination: &Path) -> Result<bool> {
    match fs::symlink_metadata(destination) {
        Ok(metadata) if metadata.file_type().is_file() => Ok(true),
        Ok(_) => bail!(
            "{} is not a regular file; refusing to replace it",
            destination.display()
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => {
            Err(error).wrap_err_with(|| format!("Could not inspect {}", destination.display()))
        }
    }
}

pub fn write(destination: &Path, contents: &str, replace: bool) -> Result<()> {
    let present = exists(destination)?;
    if present && !replace {
        bail!(
            "{} already exists; use --force to replace it",
            destination.display()
        );
    }
    let parent = destination
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut staged =
        NamedTempFile::new_in(parent).wrap_err("Could not create a temporary design file")?;
    staged
        .write_all(contents.as_bytes())
        .wrap_err("Could not write the design file")?;
    staged
        .as_file()
        .sync_all()
        .wrap_err("Could not flush the design file")?;
    if present && replace {
        // Atomic rename replaces the directory entry, never follows a symlink.
        staged.persist(destination).map_err(|error| error.error)
    } else {
        // Do not clobber a file created after our existence check.
        staged
            .persist_noclobber(destination)
            .map_err(|error| error.error)
    }
    .wrap_err_with(|| format!("Could not save {}", destination.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_exact_bytes_and_requires_explicit_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("DESIGN.md");
        let contents = "# Design\r\nlicense: keep\n";
        write(&path, contents, false).unwrap();
        assert_eq!(fs::read(&path).unwrap(), contents.as_bytes());
        assert!(write(&path, "replacement", false).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), contents);
        write(&path, "replacement", true).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "replacement");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn refuses_directory() {
        let dir = tempfile::tempdir().unwrap();
        assert!(write(dir.path(), "no", true).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn refuses_symlinks_including_dangling_links() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target");
        let link = dir.path().join("DESIGN.md");
        symlink(&target, &link).unwrap();
        assert!(write(&link, "no", true).is_err());
        fs::write(&target, "original").unwrap();
        assert!(write(&link, "no", true).is_err());
        assert_eq!(fs::read_to_string(target).unwrap(), "original");
    }
}
