//! Reads Git objects through one `git cat-file --batch` process, so staged scans
//! of large repositories do not start one Git process per blob.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    process::{Command, Stdio},
};

/// The error for any `git cat-file` failure; the scan fails closed on it.
pub(crate) const CAT_FILE_FAILED: &str = "Git cat-file failed";

/// Reads many blobs through one `git cat-file --batch` process instead of one
/// process per blob, which dominated staged scans of large repositories.
pub(crate) fn git_blobs<'a>(
    root: &Path,
    oids: impl IntoIterator<Item = &'a str>,
) -> Result<BTreeMap<String, Vec<u8>>, String> {
    let unique: BTreeSet<&str> = oids.into_iter().collect();
    if unique.is_empty() {
        return Ok(BTreeMap::new());
    }
    let mut request = String::new();
    for oid in &unique {
        request.push_str(oid);
        request.push('\n');
    }
    let output = run_cat_file_batch(root, request)?;
    parse_cat_file_batch(&output, &unique)
}

/// Runs `git cat-file --batch` with `request` on stdin and returns its stdout.
fn run_cat_file_batch(root: &Path, request: String) -> Result<Vec<u8>, String> {
    use std::io::{Read as _, Write as _};
    let mut child = Command::new("git")
        .args(["--no-replace-objects", "cat-file", "--batch"])
        .current_dir(root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("cannot run Git: {e}"))?;
    let mut stdin = child.stdin.take().ok_or("cannot run Git: no stdin")?;
    // Write from a thread so a large request cannot deadlock against stdout.
    let writer = std::thread::spawn(move || stdin.write_all(request.as_bytes()));
    let mut output = Vec::new();
    let read = child
        .stdout
        .take()
        .ok_or("cannot run Git: no stdout")?
        .read_to_end(&mut output);
    let wrote = writer.join().map_err(|_| CAT_FILE_FAILED)?;
    let status = child.wait().map_err(|e| format!("cannot run Git: {e}"))?;
    if read.is_err() || wrote.is_err() || !status.success() {
        return Err(CAT_FILE_FAILED.into());
    }
    Ok(output)
}

/// Parses `git cat-file --batch` output, failing closed on any object that is
/// missing, is not a blob, or is truncated.
fn parse_cat_file_batch(
    output: &[u8],
    oids: &BTreeSet<&str>,
) -> Result<BTreeMap<String, Vec<u8>>, String> {
    let mut blobs = BTreeMap::new();
    let mut rest = output;
    for oid in oids {
        let newline = rest
            .iter()
            .position(|byte| *byte == b'\n')
            .ok_or(CAT_FILE_FAILED)?;
        let header = std::str::from_utf8(&rest[..newline]).map_err(|_| CAT_FILE_FAILED)?;
        let mut fields = header.split(' ');
        let (Some(found), Some("blob"), Some(size), None) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            return Err(CAT_FILE_FAILED.into());
        };
        let size: usize = size.parse().map_err(|_| CAT_FILE_FAILED)?;
        let body = &rest[newline + 1..];
        if found != *oid || body.len() < size + 1 || body[size] != b'\n' {
            return Err(CAT_FILE_FAILED.into());
        }
        blobs.insert((*oid).to_string(), body[..size].to_vec());
        rest = &body[size + 1..];
    }
    Ok(blobs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cat_file_batch_parses_every_blob_and_fails_closed_on_bad_records() {
        let oids = BTreeSet::from(["aa", "bb"]);
        let parsed = parse_cat_file_batch(b"aa blob 3\nx\ny\nbb blob 0\n\n", &oids)
            .expect("well-formed batch output");
        assert_eq!(parsed["aa"], b"x\ny");
        assert_eq!(parsed["bb"], b"");
        for broken in [
            &b"aa missing\n"[..],
            b"aa tree 0\n\nbb blob 0\n\n",
            b"aa blob 3\nxy",
            b"aa blob 1\nxzbb blob 0\n\n",
            b"bb blob 0\n\naa blob 0\n\n",
            b"aa blob 0 extra\n\nbb blob 0\n\n",
            b"aa blob 0\n\n",
        ] {
            assert_eq!(
                parse_cat_file_batch(broken, &oids),
                Err(CAT_FILE_FAILED.into()),
                "{}",
                String::from_utf8_lossy(broken)
            );
        }
        assert!(git_blobs(Path::new("."), []).expect("no blobs").is_empty());
    }
}
