//! Local OCR only. The Store package uses its own executable and models,
//! independent of PATH, machine language settings and the PDF's filename.
use super::*;
use std::io::{Read, Seek};

fn command() -> Result<Command, String> {
    #[cfg(windows)]
    let mut cmd = {
        use std::os::windows::process::CommandExt;
        let dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|p| p.join("ocr")))
            .ok_or("Could not locate the LawPDF OCR folder.")?;
        // Exercise the staged binaries before packaging on Windows CI.
        // Installed builds only resolve the engine next to LawPDF.
        #[cfg(test)]
        let dir = std::env::var_os("LAWPDF_WINDOWS_OCR_DIR")
            .map(PathBuf::from)
            .unwrap_or(dir);
        let exe = dir.join("tesseract.exe");
        let mut cmd = if exe.is_file() {
            let mut cmd = Command::new(exe);
            cmd.current_dir(&dir).env("TESSDATA_PREFIX", "tessdata");
            cmd
        } else if cfg!(feature = "microsoft-store") {
            return Err("The offline OCR engine is missing. Repair LawPDF in Windows Settings > Apps, then retry.".into());
        } else {
            Command::new("tesseract")
        };
        cmd.creation_flags(0x0800_0000);
        cmd
    };
    #[cfg(not(windows))]
    let mut cmd = Command::new("tesseract");
    cmd.stdin(Stdio::null()).env("OMP_THREAD_LIMIT", "1");
    Ok(cmd)
}

// Large pages can exceed the Windows pipe buffer. Redirect both outputs
// before waiting so the child can finish even on a text-dense page.
fn run(mut cmd: Command, timeout: Duration) -> Result<String, String> {
    let io_error = |e| format!("Could not prepare local OCR output: {e}");
    let mut out = tempfile::tempfile().map_err(io_error)?;
    let mut err = tempfile::tempfile().map_err(io_error)?;
    cmd.stdout(out.try_clone().map_err(io_error)?)
        .stderr(err.try_clone().map_err(io_error)?);
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Could not start Tesseract: {e}"))?;
    let start = Instant::now();
    let exit = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if start.elapsed() < timeout => thread::sleep(Duration::from_millis(20)),
            other => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(match other {
                    Err(e) => format!("Could not read OCR status: {e}"),
                    _ => format!("Tesseract timed out after {} seconds.", timeout.as_secs()),
                });
            }
        }
    };
    fn read(file: &mut std::fs::File, limit: u64) -> Result<String, String> {
        let mut bytes = Vec::new();
        file.rewind()
            .and_then(|_| file.take(limit + 1).read_to_end(&mut bytes))
            .map_err(|e| format!("Cannot read OCR output: {e}"))?;
        if bytes.len() as u64 > limit {
            return Err("OCR output exceeded its size limit.".into());
        }
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }
    if !exit.success() {
        let detail = read(&mut err, 8192)?;
        return Err(format!(
            "Tesseract exited with {exit}. {}",
            preview(detail.trim(), 300)
        ));
    }
    read(&mut out, 32 * 1024 * 1024)
}

pub(super) fn version() -> Result<String, String> {
    let mut cmd = command()?;
    cmd.arg("--version");
    let text = run(cmd, Duration::from_secs(10))?;
    Ok(text.lines().next().unwrap_or("Tesseract").trim().to_owned())
}

pub(super) fn available(hebrew: bool) -> Result<LocalOcrEngine, String> {
    let mut cmd = command()?;
    cmd.arg("--list-langs");
    let langs = run(cmd, Duration::from_secs(10))?;
    let has = |code: &str| langs.lines().any(|l| l.trim() == code);
    if !has("eng") || (hebrew && !has("heb")) {
        return Err(if cfg!(windows) {
            "Missing OCR language files. Repair LawPDF in Windows Settings > Apps, then retry."
                .into()
        } else {
            "Install Tesseract's English (eng) and Hebrew (heb) language data, then retry.".into()
        });
    }
    Ok(if hebrew {
        LocalOcrEngine::Hebrew
    } else {
        LocalOcrEngine::Tesseract
    })
}

pub(super) fn recognize(path: &Path, hebrew: bool) -> Result<OcrPage, String> {
    let mut cmd = command()?;
    let input = std::fs::File::open(path).map_err(|e| format!("Could not read OCR image: {e}"))?;
    let langs = if hebrew { "heb+eng" } else { "eng" };
    cmd.stdin(input).args([
        "stdin",
        "stdout",
        "-l",
        langs,
        "--psm",
        LOCAL_TESSERACT_PSM,
        "-c",
        "tessedit_create_tsv=1",
    ]);
    let output = run(cmd, LOCAL_TESSERACT_TIMEOUT)?;
    parse_tsv(&output, hebrew)
}

fn parse_tsv(output: &str, bilingual: bool) -> Result<OcrPage, String> {
    let mut size = None;
    let mut text = String::new();
    let mut words = Vec::new();
    let mut separator = "";
    for row in output.lines().skip(1) {
        let mut cols = row.splitn(12, '\t');
        let level = cols.next().unwrap_or("");
        if level == "2" || level == "3" {
            separator = "\n\n";
            continue;
        }
        if level == "4" {
            if separator != "\n\n" {
                separator = "\n";
            }
            continue;
        }
        if level != "1" && level != "5" {
            continue;
        }
        let mut fields = cols.skip(5);
        let mut number = || {
            fields
                .next()
                .and_then(|v| v.parse::<f32>().ok())
                .filter(|v| v.is_finite())
                .ok_or("Invalid Tesseract coordinates.")
        };
        let rect = [number()?, number()?, number()?, number()?];
        if level == "1" {
            size = Some((rect[2], rect[3]));
            continue;
        }
        let raw = fields.nth(1).ok_or("Missing Tesseract word.")?.trim();
        if raw.is_empty() {
            continue;
        }
        if !text.is_empty() {
            text.push_str(separator);
        }
        let start = text.len();
        text.push_str(raw);
        if let Some(word) = OcrWord::from_pixels(
            start..text.len(),
            rect,
            size.ok_or("Missing Tesseract page size.")?,
        ) {
            words.push(word);
        }
        separator = " ";
    }
    if size.is_none() {
        return Err("Tesseract did not return page data.".into());
    }
    Ok(OcrPage {
        text: text.into(),
        words: words.into(),
        bilingual,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tsv_keeps_logical_words_and_real_page_boxes() {
        let data = "header\n1\t1\t0\t0\t0\t0\t0\t0\t200\t400\t-1\t\n5\t1\t1\t1\t1\t1\t150\t40\t40\t20\t94\tבית\n5\t1\t1\t1\t1\t2\t65\t40\t80\t20\t95\tהמשפט\n4\t1\n5\t1\t1\t1\t2\t1\t40\t80\t45\t20\t92\tCourt";
        let page = parse_tsv(data, true).unwrap();
        assert_eq!(&*page, "בית המשפט\nCourt");
        assert!(page.valid_words() && page.bilingual);
        let second = &page.words[1];
        assert_eq!(&page[second.start..second.end], "המשפט");
        assert_eq!(
            second.page_rect(200., 400.),
            crate::model::PdfRect::new(65., 340., 145., 360.)
        );
        assert!(parse_tsv("", true).is_err());
    }
}
