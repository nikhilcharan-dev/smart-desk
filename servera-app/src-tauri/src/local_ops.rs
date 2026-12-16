use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use walkdir::WalkDir;
use zip::write::SimpleFileOptions;

/// Bounds on what `extract_zip` will write. The sizes in a zip's headers are
/// only claims, so the byte limits are enforced against what is actually
/// inflated while copying.
#[derive(Clone, Copy)]
struct ExtractLimits {
    max_entries: usize,
    max_total_bytes: u64,
    max_entry_bytes: u64,
    /// Largest uncompressed:compressed ratio for one entry...
    max_ratio: u64,
    /// ...checked only once an entry is bigger than this, so a small, very
    /// repetitive text file is not mistaken for a bomb.
    ratio_floor_bytes: u64,
}

const EXTRACT_LIMITS: ExtractLimits = ExtractLimits {
    max_entries: 100_000,
    max_total_bytes: 8 * 1024 * 1024 * 1024,
    max_entry_bytes: 4 * 1024 * 1024 * 1024,
    max_ratio: 1000,
    ratio_floor_bytes: 16 * 1024 * 1024,
};

/// Read a local file, refusing one over `max` bytes instead of loading it
/// whole and leaving the caller to reject it afterwards.
pub fn read_capped(path: &str, max: u64) -> Result<Vec<u8>, String> {
    let file = File::open(path).map_err(|e| e.to_string())?;
    let mut buf = Vec::new();
    // One byte past the cap tells "exactly at the cap" from "over it".
    file.take(max + 1).read_to_end(&mut buf).map_err(|e| e.to_string())?;
    if buf.len() as u64 > max {
        return Err(format!(
            "{path} is larger than {} MB and is too large to open in the editor",
            max / (1024 * 1024)
        ));
    }
    Ok(buf)
}

/// Replace a file's contents without ever leaving it half written: the bytes
/// go to a sibling temp file, are flushed to disk, and only then renamed over
/// the target. A crash or a full disk mid-save leaves the old file intact.
/// A symlink is followed so the link itself survives, and an existing file's
/// permissions carry over.
pub fn write_atomic(path: &str, content: &[u8]) -> Result<(), String> {
    let requested = Path::new(path);
    if requested.is_dir() {
        return Err(format!("{path} is a directory"));
    }
    let target: PathBuf = std::fs::canonicalize(requested).unwrap_or_else(|_| requested.to_path_buf());
    let name = target
        .file_name()
        .ok_or_else(|| format!("{path} is not a file path"))?
        .to_string_lossy()
        .into_owned();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = target.with_file_name(format!(".{name}.servera-{}-{nanos}.tmp", std::process::id()));

    let staged = (|| -> std::io::Result<()> {
        let mut f = File::create(&tmp)?;
        f.write_all(content)?;
        f.sync_all()?;
        if let Ok(meta) = std::fs::metadata(&target) {
            let _ = std::fs::set_permissions(&tmp, meta.permissions());
        }
        Ok(())
    })();

    match staged {
        Ok(()) => std::fs::rename(&tmp, &target).map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            e.to_string()
        }),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            // A file the user may write inside a folder they may not: no temp
            // file can be made beside it, so write it directly as before.
            if e.kind() == std::io::ErrorKind::PermissionDenied {
                return std::fs::write(&target, content).map_err(|e| e.to_string());
            }
            Err(e.to_string())
        }
    }
}

pub fn create_zip(src: &str, dest: &str) -> Result<(), String> {
    let result = create_zip_inner(src, dest);
    if result.is_err() {
        // Do not leave a truncated archive that looks like a finished one.
        let _ = std::fs::remove_file(dest);
    }
    result
}

fn create_zip_inner(src: &str, dest: &str) -> Result<(), String> {
    let path = Path::new(src);
    let file = File::create(dest).map_err(|e| e.to_string())?;
    let mut zip = zip::ZipWriter::new(file);
    let options = SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .large_file(true);

    let prefix = if path.is_dir() {
        path
    } else {
        path.parent().unwrap_or(Path::new("/"))
    };

    let walk_dir = WalkDir::new(src);
    let it = walk_dir.into_iter();

    for entry in it {
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path();
        let name = path.strip_prefix(prefix)
            .map_err(|e| e.to_string())?
            .to_str()
            .ok_or("Invalid path encoding")?;

        if path.is_file() {
            zip.start_file(name, options).map_err(|e| e.to_string())?;
            let mut f = File::open(path).map_err(|e| e.to_string())?;
            // Streamed: a multi-gigabyte file never has to fit in memory.
            std::io::copy(&mut f, &mut zip).map_err(|e| e.to_string())?;
        } else if !name.is_empty() {
             zip.add_directory(name, options).map_err(|e| e.to_string())?;
        }
    }

    zip.finish().map_err(|e| e.to_string())?;
    Ok(())
}

pub fn extract_zip(src: &str, dest: &str) -> Result<(), String> {
    extract_zip_with(src, dest, EXTRACT_LIMITS)
}

fn extract_zip_with(src: &str, dest: &str, limits: ExtractLimits) -> Result<(), String> {
    let file = File::open(src).map_err(|e| e.to_string())?;
    let mut archive = zip::ZipArchive::new(file).map_err(|e| e.to_string())?;

    if archive.len() > limits.max_entries {
        return Err(format!(
            "Archive has {} entries; the limit is {}",
            archive.len(),
            limits.max_entries
        ));
    }

    let mut total: u64 = 0;
    for i in 0..archive.len() {
        let mut file = archive.by_index(i).map_err(|e| e.to_string())?;
        let outpath = match file.enclosed_name() {
            Some(path) => Path::new(dest).join(path),
            None => continue,
        };

        let name = file.name().map_err(|e| e.to_string())?.into_owned();
        if name.ends_with('/') {
            std::fs::create_dir_all(&outpath).map_err(|e| e.to_string())?;
        } else {
            if let Some(p) = outpath.parent() {
                if !p.exists() {
                    std::fs::create_dir_all(&p).map_err(|e| e.to_string())?;
                }
            }
            let compressed = file.compressed_size().max(1);
            // Never inflate more than the smaller of the per-entry cap and
            // what is left of the archive-wide budget; one byte past it is
            // how an overrun is told from an exact fit.
            let allowed = limits.max_entry_bytes.min(limits.max_total_bytes - total);
            let mut outfile = File::create(&outpath).map_err(|e| e.to_string())?;
            let written = std::io::copy(&mut (&mut file).take(allowed + 1), &mut outfile)
                .map_err(|e| e.to_string())?;
            drop(outfile);

            let reject = if written > limits.max_entry_bytes {
                Some(format!("{name} expands past the {} byte per-file limit", limits.max_entry_bytes))
            } else if written > allowed {
                Some(format!("Archive expands past the {} byte total limit", limits.max_total_bytes))
            } else if written > limits.ratio_floor_bytes && written / compressed > limits.max_ratio {
                Some(format!("{name} expands {}x, which looks like a zip bomb", written / compressed))
            } else {
                None
            };
            if let Some(msg) = reject {
                let _ = std::fs::remove_file(&outpath);
                return Err(msg);
            }
            total += written;
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("servera-local-ops-{tag}-{nanos}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn read_capped_allows_the_cap_and_refuses_one_byte_more() {
        let dir = scratch("read");
        let f = dir.join("a.txt");
        std::fs::write(&f, vec![b'x'; 1024]).unwrap();
        assert_eq!(read_capped(f.to_str().unwrap(), 1024).unwrap().len(), 1024);
        assert!(read_capped(f.to_str().unwrap(), 1023).is_err());
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn write_atomic_replaces_contents_and_leaves_no_temp_file() {
        let dir = scratch("write");
        let f = dir.join("conf.txt");
        std::fs::write(&f, b"a long original body").unwrap();
        write_atomic(f.to_str().unwrap(), b"new").unwrap();
        assert_eq!(std::fs::read(&f).unwrap(), b"new");
        write_atomic(dir.join("fresh.txt").to_str().unwrap(), b"made").unwrap();
        assert_eq!(std::fs::read(dir.join("fresh.txt")).unwrap(), b"made");
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "temp files left behind: {leftovers:?}");
        assert!(write_atomic(dir.to_str().unwrap(), b"x").is_err(), "a directory is not a file");
        std::fs::remove_dir_all(dir).ok();
    }

    fn zip_of(dir: &Path, files: &[(&str, Vec<u8>)]) -> String {
        let src = dir.join("src");
        std::fs::create_dir_all(&src).unwrap();
        for (name, body) in files {
            std::fs::write(src.join(name), body).unwrap();
        }
        let zip = dir.join("a.zip");
        create_zip(src.to_str().unwrap(), zip.to_str().unwrap()).unwrap();
        zip.to_str().unwrap().to_string()
    }

    #[test]
    fn zip_round_trips_within_limits() {
        let dir = scratch("zip-ok");
        let zip = zip_of(&dir, &[("a.txt", b"hello".to_vec()), ("b.txt", vec![b'z'; 5000])]);
        let out = dir.join("out");
        extract_zip(&zip, out.to_str().unwrap()).unwrap();
        assert_eq!(std::fs::read(out.join("a.txt")).unwrap(), b"hello");
        assert_eq!(std::fs::read(out.join("b.txt")).unwrap().len(), 5000);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn extract_keeps_hostile_entry_names_inside_the_destination() {
        let dir = scratch("zip-slip");
        let path = dir.join("evil.zip");
        let mut zip = zip::ZipWriter::new(File::create(&path).unwrap());
        for name in ["../escaped.txt", "a/../../escaped2.txt", "/rooted.txt"] {
            zip.start_file(name, SimpleFileOptions::default()).unwrap();
            zip.write_all(b"x").unwrap();
        }
        zip.finish().unwrap();

        let out = dir.join("out");
        extract_zip(path.to_str().unwrap(), out.to_str().unwrap()).unwrap();
        assert!(!dir.join("escaped.txt").exists(), "`..` escaped the destination");
        assert!(!dir.join("escaped2.txt").exists(), "nested `..` escaped the destination");
        // An absolute name is re-rooted under the destination.
        assert!(out.join("rooted.txt").exists());
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn extract_enforces_entry_count_size_and_ratio() {
        let dir = scratch("zip-limits");
        let zip = zip_of(&dir, &[("a.txt", b"one".to_vec()), ("b.txt", vec![0u8; 200_000])]);
        let open = ExtractLimits {
            max_entries: 100,
            max_total_bytes: 1 << 30,
            max_entry_bytes: 1 << 30,
            max_ratio: 1_000_000,
            ratio_floor_bytes: 0,
        };
        let go = |limits: ExtractLimits, tag: &str| {
            extract_zip_with(&zip, dir.join(tag).to_str().unwrap(), limits)
        };
        go(open, "ok").unwrap();

        // The archive holds two files.
        assert!(go(ExtractLimits { max_entries: 1, ..open }, "n").unwrap_err().contains("entries"));
        assert!(go(ExtractLimits { max_entry_bytes: 1000, ..open }, "e").unwrap_err().contains("per-file"));
        assert!(go(ExtractLimits { max_total_bytes: 100_000, ..open }, "t").unwrap_err().contains("total"));
        assert!(go(ExtractLimits { max_ratio: 10, ..open }, "r").unwrap_err().contains("zip bomb"));
        // A tiny, repetitive file under the floor is not a bomb.
        go(ExtractLimits { max_ratio: 10, ratio_floor_bytes: 1 << 20, ..open }, "floor").unwrap();
        std::fs::remove_dir_all(dir).ok();
    }
}
