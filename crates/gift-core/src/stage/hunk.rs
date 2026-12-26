use super::*;

fn unsupported() -> GiftError {
    reject("仅支持未截断、无模式变化的普通文本修改，请刷新或用 Git 处理")
}

// 独立应用一块时，前面未选中的块不会造成行号偏移。两端都以当前索引的起点定位。
fn isolate(text: &str, index: usize, reverse: bool) -> GiftResult<String> {
    if text.len() > 128 * 1024 || !text.ends_with('\n') || text.contains(['\0', '\u{fffd}']) {
        return Err(unsupported());
    }
    let mut lines = text.split_inclusive('\n');
    let header = lines.by_ref().take(4).collect::<Vec<_>>();
    if header.len() != 4
        || !header[0].starts_with("diff --git ")
        || !header[1].starts_with("index ")
        || !matches!(
            header[1].split_ascii_whitespace().last(),
            Some("100644" | "100755")
        )
        || !header[2].starts_with("--- ")
        || !header[3].starts_with("+++ ")
    {
        return Err(unsupported());
    }
    let mut out = header.concat();
    let mut count = 0;
    for line in lines {
        if let Some(rest) = line.strip_prefix("@@ -") {
            count += 1;
            if count != index.saturating_add(1) {
                continue;
            }
            let (ranges, _) = rest.split_once(" @@").ok_or_else(unsupported)?;
            let (old, new) = ranges.split_once(" +").ok_or_else(unsupported)?;
            let (old_start, old_count) = old.split_once(',').unwrap_or((old, "1"));
            let (new_start, new_count) = new.split_once(',').unwrap_or((new, "1"));
            let start = if reverse { new_start } else { old_start };
            if [start, old_count, new_count]
                .iter()
                .any(|n| n.parse::<usize>().is_err() || *n == "0")
            {
                return Err(unsupported());
            }
            out.push_str(&format!(
                "@@ -{start},{old_count} +{start},{new_count} @@\n"
            ));
        } else if count == 0 || !line.starts_with([' ', '+', '-', '\\']) {
            return Err(unsupported());
        } else if count == index.saturating_add(1) {
            out.push_str(line);
        }
    }
    if count <= index {
        return Err(unsupported());
    }
    Ok(out)
}

impl Selection {
    pub fn with_preview(mut self, text: String) -> Self {
        self.preview = Some(text);
        self
    }
    pub fn hunk_patch(&self, index: usize) -> GiftResult<String> {
        if self.change.status != 'M'
            || !matches!(self.change.layer, Layer::Staged | Layer::Unstaged)
        {
            return Err(unsupported());
        }
        isolate(
            self.preview.as_deref().ok_or_else(stale)?,
            index,
            self.change.layer == Layer::Staged,
        )
    }
    pub fn apply_hunk(self, index: usize) -> GiftResult<()> {
        let patch = self.hunk_patch(index)?;
        let path = self.change.path.to_str().ok_or_else(stale)?;
        self.check_filter(path)?;
        self.check(false, true)?;
        if self.preview.as_ref() != Some(&scm::patch(&self.root, &self.change)?) {
            return Err(stale());
        }
        let mut args = vec![
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "apply.ignoreWhitespace=no",
            "apply",
            "-p1",
            "--cached",
            "--whitespace=nowarn",
        ];
        if self.change.layer == Layer::Staged {
            args.push("--reverse");
        }
        args.extend(["--numstat", "-z"]);
        let stats = git::local_input(&self.root, &args, patch.as_bytes())?.stdout;
        let stats = std::str::from_utf8(&stats).map_err(|_| unsupported())?;
        if stats.splitn(3, '\t').nth(2) != Some(format!("{path}\0").as_str()) {
            return Err(unsupported());
        }
        args.truncate(args.len() - 2);
        args.push("--check");
        git::local_input(&self.root, &args, patch.as_bytes())?;
        args.pop();
        self.check(false, true)?;
        git::local_input(&self.root, &args, patch.as_bytes())?;
        self.check(true, true)
            .map_err(|e| reject(&format!("索引命令已执行，请核对结果 · {e}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    const NAME: &str = "sub/:(glob)*\n中.rs";
    fn setup() -> (tempfile::TempDir, PathBuf, String) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let base = (1..=60).map(|i| format!("row {i}\n")).collect::<String>();
        fs::create_dir(root.join("sub")).unwrap();
        fs::write(root.join(NAME), &base).unwrap();
        for cmd in [
            &["init", "-b", "main"][..],
            &["add", "."],
            &[
                "-c",
                "user.name=test",
                "-c",
                "user.email=test@example.org",
                "commit",
                "-m",
                "init",
            ],
        ] {
            git::run_ok(&root, cmd).unwrap();
        }
        (temp, root, base)
    }
    fn pick(root: &Path, layer: Layer) -> Selection {
        let s = scm::scan(root).unwrap();
        let c = s.changes.iter().find(|c| c.layer == layer).unwrap();
        Selection::capture(root, &s.branch, c)
            .unwrap()
            .with_preview(scm::patch(root, c).unwrap())
    }
    fn index(root: &Path) -> String {
        git::raw_text(root, &["show", &format!(":{NAME}")]).unwrap()
    }
    #[test]
    fn select_second_then_first_then_reverse_with_both_layers() {
        let (_t, p, base) = setup();
        let f = p.join(NAME);
        let first = base.replace("row 5\n", "added\nrow 5\n");
        let second = base.replace("row 50\n", "changed\n");
        let all = first.replace("row 50\n", "changed\n");
        fs::write(&f, &all).unwrap();
        pick(&p, Layer::Unstaged).apply_hunk(1).unwrap();
        assert_eq!(index(&p), second);
        assert!(pick(&p, Layer::Unstaged).apply().is_err());
        pick(&p, Layer::Unstaged).apply_hunk(0).unwrap();
        assert_eq!(index(&p), all);
        pick(&p, Layer::Staged).apply_hunk(1).unwrap();
        assert_eq!(index(&p), first);
        pick(&p, Layer::Staged).apply_hunk(0).unwrap();
        assert_eq!(index(&p), base);
        assert_eq!(fs::read_to_string(f).unwrap(), all);
    }
    #[test]
    fn stale_invalid_and_unsupported_previews_cannot_write() {
        let (_t, p, base) = setup();
        let f = p.join(NAME);
        fs::write(&f, "modified\n").unwrap();
        let old = pick(&p, Layer::Unstaged);
        fs::write(&f, "again\n").unwrap();
        assert!(old.apply_hunk(0).is_err());
        let mut wrong = pick(&p, Layer::Unstaged);
        wrong.preview = Some(wrong.preview.unwrap().replace("+again", "+wrong"));
        assert!(wrong.apply_hunk(0).is_err());
        assert!(pick(&p, Layer::Unstaged).apply_hunk(1).is_err());
        for bytes in [b"binary\0data".to_vec(), vec![b'a'; 132000]] {
            fs::write(&f, bytes).unwrap();
            assert!(pick(&p, Layer::Unstaged).apply_hunk(0).is_err());
        }
        fs::write(&f, "changed\n").unwrap();
        fs::set_permissions(&f, fs::Permissions::from_mode(0o755)).unwrap();
        git::run_ok(&p, &["config", "core.filemode", "true"]).unwrap();
        assert!(pick(&p, Layer::Unstaged).apply_hunk(0).is_err());
        assert_eq!(index(&p), base);
    }
}
