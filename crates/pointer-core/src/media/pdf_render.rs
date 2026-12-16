//! Render PDF pages to JPEG via Pdfium (Rust bindings + bundled/cache library).
//! No external CLI tools (poppler/pdftoppm).
//!
//! All pdfium work runs on a single process-wide worker thread that owns the only
//! `Pdfium` engine. Callers submit jobs and await a reply, so concurrent PDF calls
//! are serialized without holding pdfium's global init lock on tokio threads.

use crate::media::jpeg_vision::{prepare_dynamic_image_for_vision, VISION_IMAGE_MAX_LONG_EDGE};
use crate::media::pdf::{
    PdfPageRange, MAX_PDF_IMAGE_BYTES, MAX_PDF_PAGES_PER_CALL, PDF_RENDER_DPI,
};
use anyhow::{Context, Result};
use base64::Engine as _;
use image::GenericImageView;
use pdfium_auto::bind_pdfium_silent;
use pdfium_render::prelude::*;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, OnceLock};
use tokio::sync::oneshot;

enum PdfJob {
    Available {
        reply: oneshot::Sender<Result<()>>,
    },
    PageCount {
        bytes: Arc<[u8]>,
        file_name: String,
        reply: oneshot::Sender<Result<usize>>,
    },
    Render {
        bytes: Arc<[u8]>,
        file_name: String,
        range: PdfPageRange,
        reply: oneshot::Sender<Result<Vec<String>>>,
    },
}

struct PdfWorker {
    tx: Sender<PdfJob>,
}

impl PdfWorker {
    fn spawn() -> Result<Self> {
        let (tx, rx) = mpsc::channel::<PdfJob>();
        std::thread::Builder::new()
            .name("pdfium-worker".to_string())
            .spawn(move || {
                let mut pdfium: Option<Pdfium> = None;
                while let Ok(job) = rx.recv() {
                    match job {
                        PdfJob::Available { reply } => {
                            let res = ensure_pdfium(&mut pdfium).map(|_| ());
                            let _ = reply.send(res);
                        }
                        PdfJob::PageCount {
                            bytes,
                            file_name,
                            reply,
                        } => {
                            let res = ensure_pdfium(&mut pdfium).and_then(|engine| {
                                page_count_with_engine(engine, &bytes, &file_name)
                            });
                            let _ = reply.send(res);
                        }
                        PdfJob::Render {
                            bytes,
                            file_name,
                            range,
                            reply,
                        } => {
                            let res = ensure_pdfium(&mut pdfium).and_then(|engine| {
                                render_with_engine(engine, &bytes, &file_name, &range)
                            });
                            let _ = reply.send(res);
                        }
                    }
                }
            })
            .context("spawn pdfium worker thread")?;
        Ok(Self { tx })
    }

    fn submit(&self, job: PdfJob) -> Result<()> {
        self.tx
            .send(job)
            .map_err(|_| anyhow::anyhow!("pdfium worker stopped"))
    }
}

static PDF_WORKER: OnceLock<Result<PdfWorker, String>> = OnceLock::new();

fn pdf_worker() -> Result<&'static PdfWorker> {
    PDF_WORKER
        .get_or_init(|| PdfWorker::spawn().map_err(|e| format!("{e:#}")))
        .as_ref()
        .map_err(|msg| anyhow::anyhow!("pdfium worker unavailable: {msg}"))
}

fn ensure_pdfium(slot: &mut Option<Pdfium>) -> Result<&Pdfium> {
    if slot.is_none() {
        let engine =
            bind_pdfium_silent().map_err(|e| anyhow::anyhow!("pdfium unavailable: {e}"))?;
        *slot = Some(engine);
    }
    Ok(slot.as_ref().expect("pdfium initialized above"))
}

fn submit_page_count(
    bytes: Arc<[u8]>,
    file_name: String,
) -> Result<oneshot::Receiver<Result<usize>>> {
    let (reply, rx) = oneshot::channel();
    pdf_worker()?.submit(PdfJob::PageCount {
        bytes,
        file_name,
        reply,
    })?;
    Ok(rx)
}

fn submit_render(
    bytes: Arc<[u8]>,
    file_name: String,
    range: PdfPageRange,
) -> Result<oneshot::Receiver<Result<Vec<String>>>> {
    let (reply, rx) = oneshot::channel();
    pdf_worker()?.submit(PdfJob::Render {
        bytes,
        file_name,
        range,
        reply,
    })?;
    Ok(rx)
}

pub fn pdfium_render_available() -> bool {
    let (reply, rx) = oneshot::channel();
    if pdf_worker()
        .and_then(|worker| worker.submit(PdfJob::Available { reply }))
        .is_err()
    {
        return false;
    }
    matches!(rx.blocking_recv(), Ok(Ok(())))
}

pub fn pdfium_page_count(bytes: &[u8], file_name: &str) -> Result<usize> {
    let rx = submit_page_count(Arc::from(bytes), file_name.to_string())?;
    rx.blocking_recv()
        .map_err(|_| anyhow::anyhow!("pdfium worker dropped reply"))?
}

pub async fn pdfium_page_count_async(bytes: Arc<[u8]>, file_name: String) -> Result<usize> {
    let rx = submit_page_count(bytes, file_name)?;
    rx.await
        .map_err(|_| anyhow::anyhow!("pdfium worker dropped reply"))?
}

fn page_count_with_engine(pdfium: &Pdfium, bytes: &[u8], file_name: &str) -> Result<usize> {
    let document = pdfium
        .load_pdf_from_byte_slice(bytes, None)
        .with_context(|| format!("pdfium load {file_name}"))?;
    Ok(document.pages().len() as usize)
}

/// Pdfium `scale_page_by_factor` for vision: cap pixel count at [`VISION_IMAGE_MAX_LONG_EDGE`]
/// on the long side; never exceed [`PDF_RENDER_DPI`].
pub fn pdf_render_scale_for_page(long_pts: f32) -> f32 {
    let long_pts = long_pts.max(1.0);
    let scale_dpi = PDF_RENDER_DPI as f32 / 72.0;
    let long_px_at_dpi = long_pts * scale_dpi;
    if long_px_at_dpi <= VISION_IMAGE_MAX_LONG_EDGE as f32 {
        scale_dpi
    } else {
        VISION_IMAGE_MAX_LONG_EDGE as f32 / long_pts
    }
}

/// Render each page in `range` to base64 JPEG for vision models.
pub fn render_pdf_pages_base64_range(
    bytes: &[u8],
    file_name: &str,
    range: &PdfPageRange,
) -> Result<Vec<String>> {
    let rx = submit_render(Arc::from(bytes), file_name.to_string(), *range)?;
    rx.blocking_recv()
        .map_err(|_| anyhow::anyhow!("pdfium worker dropped reply"))?
}

pub async fn render_pdf_pages_base64_range_async(
    bytes: Arc<[u8]>,
    file_name: String,
    range: PdfPageRange,
) -> Result<Vec<String>> {
    let rx = submit_render(bytes, file_name, range)?;
    rx.await
        .map_err(|_| anyhow::anyhow!("pdfium worker dropped reply"))?
}

fn render_with_engine(
    pdfium: &Pdfium,
    bytes: &[u8],
    file_name: &str,
    range: &PdfPageRange,
) -> Result<Vec<String>> {
    let document = pdfium
        .load_pdf_from_byte_slice(bytes, None)
        .with_context(|| format!("pdfium load {file_name}"))?;

    let page_count = document.pages().len() as usize;
    if page_count == 0 {
        anyhow::bail!("pdf {file_name} has no pages");
    }

    let first = range.start;
    let last = range.end.min(first + MAX_PDF_PAGES_PER_CALL - 1);
    let mut frames = Vec::new();

    for page_index in first..=last {
        if frames.len() >= MAX_PDF_PAGES_PER_CALL {
            break;
        }
        let pdfium_index = (page_index - 1) as u16;
        if pdfium_index as usize >= page_count {
            log::warn!("pdf {file_name}: page {page_index} exceeds pdfium page count {page_count}");
            break;
        }
        let page = document
            .pages()
            .get(pdfium_index)
            .with_context(|| format!("pdfium page {page_index} in {file_name}"))?;

        let w_pts = page.width().value;
        let h_pts = page.height().value;
        let long_pts = w_pts.max(h_pts);
        let scale = pdf_render_scale_for_page(long_pts);
        let approx_long_px = (long_pts * scale).round() as u32;

        let config = PdfRenderConfig::new()
            .scale_page_by_factor(scale)
            .render_form_data(true);

        let bitmap = page
            .render_with_config(&config)
            .with_context(|| format!("pdfium render page {page_index} in {file_name}"))?;

        let dynamic = bitmap.as_image();
        let (rw, rh) = dynamic.dimensions();
        let label = format!("{file_name} page {page_index}");
        let jpeg = prepare_dynamic_image_for_vision(dynamic, &label)
            .with_context(|| format!("prepare vision jpeg page {page_index} in {file_name}"))?;

        if jpeg.is_empty() {
            log::warn!("pdf {file_name} page {page_index}: empty jpeg after render");
            continue;
        }
        if jpeg.len() > MAX_PDF_IMAGE_BYTES {
            log::warn!(
                "pdf {file_name} page {page_index}: rendered {} bytes exceeds limit; skipping",
                jpeg.len()
            );
            continue;
        }

        log::info!(
            "pdf {file_name} page {page_index}: pdfium render {rw}x{rh} (scale={scale:.3}, ~{approx_long_px}px long) -> {} bytes jpeg",
            jpeg.len()
        );
        frames.push(base64::engine::general_purpose::STANDARD.encode(&jpeg));
    }

    if frames.is_empty() {
        anyhow::bail!(
            "pdfium produced no usable page images for {file_name} (pages {first}-{last})"
        );
    }
    Ok(frames)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn minimal_one_page_pdf() -> Vec<u8> {
        let content = "BT /F1 12 Tf 72 100 Td (hello) Tj ET\n";
        let objects = [
            "1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n".to_string(),
            "2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n".to_string(),
            "3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>\nendobj\n".to_string(),
            format!(
                "4 0 obj\n<< /Length {} >>\nstream\n{}endstream\nendobj\n",
                content.len(),
                content
            ),
            "5 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj\n"
                .to_string(),
        ];
        let mut out = b"%PDF-1.4\n".to_vec();
        let mut offsets = Vec::with_capacity(objects.len());
        for obj in &objects {
            offsets.push(out.len());
            out.extend_from_slice(obj.as_bytes());
        }
        let xref_pos = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n", objects.len() + 1).as_bytes());
        out.extend_from_slice(b"0000000000 65535 f \n");
        for off in offsets {
            out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_pos}\n%%EOF\n",
                objects.len() + 1
            )
            .as_bytes(),
        );
        out
    }

    #[test]
    fn concurrent_pdf_calls_do_not_deadlock() {
        if !pdfium_render_available() {
            return;
        }
        let pdf: Arc<[u8]> = Arc::from(minimal_one_page_pdf());
        let (a_done_tx, a_done_rx) = std::sync::mpsc::channel();
        let (b_done_tx, b_done_rx) = std::sync::mpsc::channel();
        let pdf_a = pdf.clone();
        let a = std::thread::spawn(move || {
            let pages = pdfium_page_count(&pdf_a, "a.pdf").expect("a page count");
            a_done_tx.send(pages).unwrap();
            b_done_rx
                .recv_timeout(std::time::Duration::from_secs(5))
                .expect("b did not finish — concurrent pdfium call deadlocked")
        });
        let pdf_b = pdf;
        let b = std::thread::spawn(move || {
            let pages = a_done_rx
                .recv_timeout(std::time::Duration::from_secs(5))
                .expect("a did not start");
            let count = pdfium_page_count(&pdf_b, "b.pdf").expect("b page count");
            b_done_tx.send(count).unwrap();
            pages
        });
        assert_eq!(a.join().expect("a thread"), 1);
        assert_eq!(b.join().expect("b thread"), 1);
    }

    #[test]
    fn pdf_render_scale_caps_oversized_scan_pages() {
        let scale = pdf_render_scale_for_page(2480.0);
        assert!((scale - 1400.0 / 2480.0).abs() < 0.001);
        assert!((2480.0 * scale).round() as u32 <= VISION_IMAGE_MAX_LONG_EDGE);
    }

    #[test]
    fn pdf_render_scale_uses_dpi_for_small_pages() {
        let scale = pdf_render_scale_for_page(400.0);
        assert!((scale - PDF_RENDER_DPI as f32 / 72.0).abs() < 0.001);
    }

    #[test]
    fn pdf_render_scale_clamps_a4_to_vision_long_edge() {
        let scale = pdf_render_scale_for_page(841.9);
        let long_px = 841.9 * scale;
        assert!(long_px <= VISION_IMAGE_MAX_LONG_EDGE as f32 + 1.0);
    }

    #[test]
    fn pdfium_page_count_and_render_on_same_thread() {
        if !pdfium_render_available() {
            return;
        }
        let Ok(path) = std::env::var("POINTER_PDFIUM_PROBE_PDF") else {
            return;
        };
        if !std::path::Path::new(&path).exists() {
            return;
        }
        let bytes = std::fs::read(&path).expect("read pdf");
        let t0 = std::time::Instant::now();
        let total = super::pdfium_page_count(&bytes, "probe.pdf").expect("count");
        let range = PdfPageRange {
            start: 1,
            end: 3.min(total),
            user_specified: true,
        };
        let frames = render_pdf_pages_base64_range(&bytes, "probe.pdf", &range).expect("render");
        assert!(total > 0);
        assert_eq!(frames.len(), range.end.min(total));
        assert!(t0.elapsed().as_secs() < 15);
    }

    #[test]
    #[ignore = "requires pdfium download/cache"]
    fn pdfium_renders_local_pdf_when_available() {
        if !pdfium_render_available() {
            return;
        }
        let Ok(path) = std::env::var("POINTER_PDFIUM_PROBE_PDF") else {
            return;
        };
        if !std::path::Path::new(&path).exists() {
            return;
        }
        let bytes = std::fs::read(&path).expect("read pdf");
        let range = PdfPageRange {
            start: 1,
            end: 1,
            user_specified: true,
        };
        let frames = render_pdf_pages_base64_range(&bytes, "probe.pdf", &range).unwrap();
        assert_eq!(frames.len(), 1);
        assert!(frames[0].len() > 1000);
    }

    #[test]
    #[ignore = "requires pdfium; batch probe on local weilin output PDFs"]
    fn pdf_page_count_batch_weilin_output() {
        use crate::media::pdf::pdf_page_count;
        use std::ffi::OsStr;
        use std::path::Path;

        if !pdfium_render_available() {
            eprintln!("pdfium unavailable, skip");
            return;
        }

        let Ok(dir_raw) = std::env::var("POINTER_PDFIUM_PROBE_DIR") else {
            eprintln!("POINTER_PDFIUM_PROBE_DIR unset, skip");
            return;
        };
        let dir = Path::new(&dir_raw);
        if !dir.is_dir() {
            eprintln!("output dir missing, skip");
            return;
        }

        let mut entries: Vec<_> = std::fs::read_dir(dir)
            .expect("read dir")
            .filter_map(|e| e.ok())
            .filter(|e| {
                e.path()
                    .extension()
                    .is_some_and(|ext| ext == OsStr::new("pdf"))
            })
            .collect();
        entries.sort_by_key(|e| e.file_name());

        eprintln!(
            "{:<40} {:>6} {:>6}  note",
            "file", "pdfium", "poppler"
        );
        eprintln!("{}", "-".repeat(70));

        let mut pdfium_poppler_mismatch = 0usize;

        for entry in &entries {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("read {name}: {e}"));

            let pdfium = pdf_page_count(&bytes, &name).unwrap_or(0);

            let poppler = std::process::Command::new("pdfinfo")
                .arg(&path)
                .output()
                .ok()
                .and_then(|out| {
                    String::from_utf8(out.stdout).ok().and_then(|s| {
                        s.lines()
                            .find(|l| l.starts_with("Pages:"))
                            .and_then(|l| l.split_whitespace().nth(1))
                            .and_then(|n| n.parse::<usize>().ok())
                    })
                })
                .unwrap_or(0);

            let mut note = String::new();
            if poppler > 0 && pdfium != poppler {
                pdfium_poppler_mismatch += 1;
                note.push_str("pdfium!=poppler ");
            }
            if pdfium == 0 {
                note.push_str("pdfium-zero ");
            }

            eprintln!("{name:<40} {pdfium:>6} {poppler:>6}  {note}");
        }

        eprintln!("{}", "-".repeat(70));
        eprintln!(
            "total={} pdfium!=poppler={}",
            entries.len(),
            pdfium_poppler_mismatch
        );

        assert!(
            pdfium_poppler_mismatch == 0,
            "pdf_page_count should match poppler on all readable PDFs"
        );
    }

    #[test]
    #[ignore = "requires pdfium download/cache"]
    fn pdfium_renders_oversized_scan_pdf_when_available() {
        if !pdfium_render_available() {
            return;
        }
        let Ok(path) = std::env::var("POINTER_PDFIUM_PROBE_PDF") else {
            return;
        };
        if !std::path::Path::new(&path).exists() {
            return;
        }
        let bytes = std::fs::read(&path).expect("read pdf");
        let range = PdfPageRange {
            start: 1,
            end: 1,
            user_specified: true,
        };
        let t0 = std::time::Instant::now();
        let frames = render_pdf_pages_base64_range(&bytes, "probe.pdf", &range).unwrap();
        eprintln!("scan pdf render elapsed: {}ms", t0.elapsed().as_millis());
        assert_eq!(frames.len(), 1);
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(&frames[0])
            .unwrap();
        let img = image::load_from_memory(&decoded).unwrap();
        assert!(img.width().max(img.height()) <= VISION_IMAGE_MAX_LONG_EDGE);
        assert!(decoded.len() <= crate::media::jpeg_vision::VISION_JPEG_MAX_BYTES);
    }
}
