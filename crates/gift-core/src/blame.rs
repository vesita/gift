//! 将 Git 的逐行归属与当前工作区源码核对，行号从 1 开始。
use crate::{GiftError, GiftResult, git, scm};
use std::{
    io::Read,
    path::{Component, Path},
};

const MAX_FILE: usize = 1024 * 1024;
const MAX_OUTPUT: usize = 4 * 1024 * 1024;
const LINES: usize = 4000;

#[derive(Debug)]
pub struct Revision {
    pub oid: String,
    pub author: String,
    pub date: String,
    pub summary: String,
}
#[derive(Debug)]
pub struct Row {
    pub revision: Option<Revision>,
    pub code: String,
}
#[derive(Debug)]
pub struct Source {
    pub rows: Vec<Row>,
    pub truncated: bool,
}

fn invalid() -> GiftError {
    GiftError::Other("Git 行归属与源码不一致，按 r 重新读取".into())
}

// porcelain 始终返回 Unix 秒数与作者时区。按 400 年一轮定位公历年份。
fn date(epoch: &str, zone: &str) -> Option<String> {
    if zone.len() != 5
        || !matches!(zone.as_bytes()[0], b'+' | b'-')
        || !zone.as_bytes()[1..].iter().all(u8::is_ascii_digit)
    {
        return None;
    }
    let hour = zone[1..3].parse::<i64>().ok()?;
    let minute = zone[3..].parse::<i64>().ok()?;
    if hour >= 24 || minute >= 60 {
        return None;
    }
    let offset = (hour * 60 + minute) * 60 * if zone.starts_with('-') { -1 } else { 1 };
    let days = epoch
        .parse::<i64>()
        .ok()?
        .checked_add(offset)?
        .div_euclid(86400);
    let mut year = 1970 + 400 * days.div_euclid(146097);
    let mut day = days.rem_euclid(146097);
    loop {
        let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
        let length = if leap { 366 } else { 365 };
        if day < length {
            for (i, n) in [
                31,
                28 + i64::from(leap),
                31,
                30,
                31,
                30,
                31,
                31,
                30,
                31,
                30,
                31,
            ]
            .into_iter()
            .enumerate()
            {
                if day < n {
                    return Some(format!("{year:04}-{:02}-{:02}", i + 1, day + 1));
                }
                day -= n;
            }
            return None;
        }
        year += 1;
        day -= length;
    }
}

fn parse(output: &str, source: &str) -> GiftResult<Vec<Row>> {
    let mut rows = Vec::new();
    let mut lines = output.lines();
    for (i, code) in source.lines().take(LINES).enumerate() {
        let mut fields = lines.next().ok_or_else(invalid)?.split_ascii_whitespace();
        let oid = fields.next().ok_or_else(invalid)?;
        if !matches!(oid.len(), 40 | 64)
            || !oid.bytes().all(|b| b.is_ascii_hexdigit())
            || fields.nth(1).and_then(|n| n.parse::<usize>().ok()) != Some(i + 1)
        {
            return Err(invalid());
        }
        let (mut author, mut time, mut zone, mut summary) = (None, None, None, None);
        loop {
            let line = lines.next().ok_or_else(invalid)?;
            if let Some(actual) = line.strip_prefix('\t') {
                if actual != code {
                    return Err(invalid());
                }
                break;
            }
            match line.split_once(' ') {
                Some(("author", s)) => author = Some(s),
                Some(("author-time", s)) => time = Some(s),
                Some(("author-tz", s)) => zone = Some(s),
                Some(("summary", s)) => summary = Some(s),
                _ => {}
            }
        }
        let revision = if oid.bytes().all(|b| b == b'0') {
            None
        } else {
            Some(Revision {
                oid: oid.into(),
                author: author.ok_or_else(invalid)?.into(),
                date: date(time.ok_or_else(invalid)?, zone.ok_or_else(invalid)?)
                    .ok_or_else(invalid)?,
                summary: summary.unwrap_or_default().into(),
            })
        };
        rows.push(Row {
            revision,
            code: code.into(),
        });
    }
    if lines.next().is_some() {
        return Err(invalid());
    }
    Ok(rows)
}

pub fn inspect(file: &Path) -> GiftResult<Source> {
    if !file.is_absolute() || file.canonicalize().map_err(|e| GiftError::io(file, e))? != file {
        return Err(GiftError::Other("请选择不含链接的绝对文件路径".into()));
    }
    let dir = file.parent().ok_or_else(invalid)?;
    let top = git::raw_text(dir, &["rev-parse", "--show-toplevel"])?;
    let root = Path::new(top.strip_suffix('\n').ok_or_else(invalid)?);
    let path = file.strip_prefix(root).map_err(|_| invalid())?;
    if !path
        .components()
        .all(|c| matches!(c,Component::Normal(n) if n!=".git"))
    {
        return Err(invalid());
    }
    let name = path.to_str().ok_or_else(invalid)?;
    let read = || {
        let mut data = Vec::new();
        scm::regular_file(root, path)?
            .take(MAX_FILE as u64 + 1)
            .read_to_end(&mut data)?;
        Ok::<_, std::io::Error>(data)
    };
    let data = read().map_err(|e| GiftError::io(file, e))?;
    if data.len() > MAX_FILE || data.contains(&0) {
        return Err(GiftError::Other("仅支持 1 MiB 以内的普通文本文件".into()));
    }
    let source =
        std::str::from_utf8(&data).map_err(|_| GiftError::Other("请选择 UTF-8 文本文件".into()))?;
    if source.is_empty() {
        return Err(GiftError::Other("空文件没有可追溯的行".into()));
    }
    let tracked = git::readonly_prefix(
        root,
        &[
            "--literal-pathspecs",
            "ls-files",
            "--cached",
            "-z",
            "--",
            name,
        ],
        8192,
    )?;
    // 首次提交之前，索引可以已有条目，但 blame 尚无 HEAD 可追溯。
    let unborn = !tracked.is_empty()
        && git::run_readonly(root, &["rev-parse", "--verify", "--quiet", "HEAD"])?
            .status
            .code()
            == Some(1)
        && git::run_readonly(root, &["symbolic-ref", "-q", "HEAD"])?
            .status
            .success();
    let rows = if tracked.is_empty() || unborn {
        source
            .lines()
            .take(LINES)
            .map(|code| Row {
                revision: None,
                code: code.into(),
            })
            .collect()
    } else {
        let output = git::readonly_prefix(
            root,
            &[
                "--literal-pathspecs",
                "blame",
                "--no-textconv",
                "--line-porcelain",
                "-L",
                &format!("1,{LINES}"),
                "--",
                name,
            ],
            MAX_OUTPUT + 1,
        )?;
        if output.len() > MAX_OUTPUT {
            return Err(GiftError::Other("Git 行归属输出超过 4 MiB".into()));
        }
        parse(
            std::str::from_utf8(&output).map_err(|e| GiftError::GitUtf8(e.to_string()))?,
            source,
        )?
    };
    if read().map_err(|e| GiftError::io(file, e))? != data {
        return Err(invalid());
    }
    Ok(Source {
        rows,
        truncated: source.lines().nth(LINES).is_some(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink, process::Command};
    fn git(p: &Path, args: &[&str]) {
        let out = Command::new("git")
            .current_dir(p)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_AUTHOR_DATE", "2024-02-29T00:01:02+0800")
            .args(["-c", "user.name=示例", "-c", "user.email=test@example.test"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    }
    #[test]
    fn literal_name_local_changes_and_links() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().canonicalize().unwrap();
        git(&p, &["init", "-b", "main"]);
        let file = p.join(":(glob)*\n中.rs");
        fs::write(&file, "first\nsecond\nlast").unwrap();
        assert!(inspect(&file).unwrap().rows[0].revision.is_none());
        git(&p, &["add", "."]);
        assert!(inspect(&file).unwrap().rows[0].revision.is_none());
        git(&p, &["commit", "-m", "第一次"]);
        fs::write(&file, "first\nchanged\nlast").unwrap();
        let index = fs::read(p.join(".git/index")).unwrap();
        let result = inspect(&file).unwrap();
        let first = result.rows[0].revision.as_ref().unwrap();
        assert_eq!(first.date, "2024-02-29");
        assert_eq!(first.author, "示例");
        assert_eq!(first.summary, "第一次");
        assert!(result.rows[1].revision.is_none());
        assert_eq!(result.rows[2].code, "last");
        assert_eq!(index, fs::read(p.join(".git/index")).unwrap());
        symlink(&file, p.join("link")).unwrap();
        assert!(inspect(&p.join("link")).is_err());
        symlink(&p, p.join("alias")).unwrap();
        assert!(inspect(&p.join("alias").join(file.file_name().unwrap())).is_err());
    }
    #[test]
    fn file_bounds_and_dates() {
        assert_eq!(date("0", "-0100").unwrap(), "1969-12-31");
        assert_eq!(date("951782400", "+0000").unwrap(), "2000-02-29");
        let t = tempfile::tempdir().unwrap();
        let p = t.path().canonicalize().unwrap();
        git(&p, &["init", "-b", "main"]);
        let file = p.join("text");
        for value in [String::new(), "a\0b".into(), "x".repeat(MAX_FILE + 1)] {
            fs::write(&file, value).unwrap();
            assert!(inspect(&file).is_err());
        }
        fs::write(&file, "x\n".repeat(LINES + 1)).unwrap();
        let result = inspect(&file).unwrap();
        assert!(result.truncated);
        assert_eq!(result.rows.len(), LINES);
    }
}
