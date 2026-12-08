//! Load a system CJK font for IM chart PNG rasterization.
//!
//! Avoids linking fulgur-chart's bundled Noto Sans JP (~4.3MB) by passing
//! runtime font bytes into `render_chart_to_png`. Fulgur always uses face
//! index 0, so candidates must expose CJK glyphs on that face.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use anyhow::{anyhow, Context, Result};

/// Resolved system font used for IM chart labels.
pub struct ImChartFont {
    pub path: PathBuf,
    pub bytes: Vec<u8>,
    /// Stable identity for PNG cache keys (path + size + mtime).
    pub identity: String,
}

/// 字体缓存：**只缓存成功**。
///
/// 以前这里缓存的是 `Result`，首次失败（宿主没装 CJK 字体 / override 写错）
/// 就成了进程级永久失败：之后补装字体、改好 `POINTER_IM_CHART_FONT` 都不会
/// 重试。现在失败不写缓存，下次调用重新探测；成功才落进 `OnceLock`。
struct FontCache {
    font: OnceLock<ImChartFont>,
    /// 初始化锁：并发首次调用只有一个线程真去读盘，其余线程等它出结果，
    /// 不会各自探测出不同结论。
    init: Mutex<()>,
}

impl FontCache {
    const fn new() -> Self {
        Self {
            font: OnceLock::new(),
            init: Mutex::new(()),
        }
    }

    fn get(&self, load: impl FnOnce() -> Result<ImChartFont>) -> Result<&ImChartFont> {
        if let Some(font) = self.font.get() {
            return Ok(font);
        }
        let _guard = self.init.lock().unwrap_or_else(|e| e.into_inner());
        // 等锁期间别的线程可能已经装好了。
        if let Some(font) = self.font.get() {
            return Ok(font);
        }
        let font = load()?;
        let _ = self.font.set(font);
        self.font
            .get()
            .ok_or_else(|| anyhow!("font cache lost its just-initialized value"))
    }
}

static FONT: FontCache = FontCache::new();

/// Return the cached system CJK font, loading on first use.
///
/// 加载失败不缓存：字体补装或 override 改好后，下一次调用会重新探测。
pub fn im_chart_font() -> Result<&'static ImChartFont> {
    FONT.get(try_load_im_chart_font)
        .map_err(|e| anyhow!("im chart font: {e:#}"))
}

fn try_load_im_chart_font() -> Result<ImChartFont> {
    if let Ok(override_path) = std::env::var("POINTER_IM_CHART_FONT") {
        let trimmed = override_path.trim();
        if !trimmed.is_empty() {
            return load_font_file(Path::new(trimmed))
                .with_context(|| format!("POINTER_IM_CHART_FONT={trimmed}"));
        }
    }

    let mut last_err: Option<anyhow::Error> = None;
    for path in system_font_candidates() {
        match load_font_file(&path) {
            Ok(font) => {
                log::info!(
                    "im_chart_font: using {} ({} bytes)",
                    font.path.display(),
                    font.bytes.len()
                );
                return Ok(font);
            }
            Err(err) => {
                log::debug!("im_chart_font: skip {}: {err:#}", path.display());
                last_err = Some(err);
            }
        }
    }

    Err(last_err.unwrap_or_else(|| {
        anyhow!("no usable system CJK font found (set POINTER_IM_CHART_FONT)")
    }))
}

fn load_font_file(path: &Path) -> Result<ImChartFont> {
    let meta = fs::metadata(path).with_context(|| format!("stat {}", path.display()))?;
    if !meta.is_file() {
        anyhow::bail!("not a file");
    }
    let bytes = fs::read(path).with_context(|| format!("read {}", path.display()))?;
    if bytes.is_empty() {
        anyhow::bail!("empty font file");
    }
    // fulgur always parses face index 0 — require CJK on that face.
    let face = ttf_parser::Face::parse(&bytes, 0).map_err(|e| anyhow!("parse face 0: {e}"))?;
    if face.glyph_index('中').is_none() && face.glyph_index('人').is_none() {
        anyhow::bail!("face 0 has no CJK glyphs");
    }
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let identity = format!("{}|{}|{}", path.display(), meta.len(), mtime);
    Ok(ImChartFont {
        path: path.to_path_buf(),
        bytes,
        identity,
    })
}

fn system_font_candidates() -> Vec<PathBuf> {
    let mut out = Vec::new();

    #[cfg(target_os = "macos")]
    {
        out.extend([
            PathBuf::from("/System/Library/Fonts/Hiragino Sans GB.ttc"),
            PathBuf::from("/System/Library/Fonts/PingFang.ttc"),
            PathBuf::from("/System/Library/Fonts/MSYH.TTC"),
            PathBuf::from("/System/Library/Fonts/Supplemental/Arial Unicode.ttf"),
            PathBuf::from("/Library/Fonts/Arial Unicode.ttf"),
            PathBuf::from("/System/Library/Fonts/STHeiti Light.ttc"),
            PathBuf::from("/System/Library/Fonts/Supplemental/Songti.ttc"),
        ]);
    }

    #[cfg(target_os = "windows")]
    {
        let windir = std::env::var_os("WINDIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        let fonts = windir.join("Fonts");
        out.extend([
            fonts.join("msyh.ttc"),
            fonts.join("msyh.ttf"),
            fonts.join("msyhbd.ttc"),
            fonts.join("simhei.ttf"),
            fonts.join("simsun.ttc"),
            fonts.join("arialuni.ttf"),
        ]);
    }

    #[cfg(target_os = "linux")]
    {
        out.extend([
            PathBuf::from("/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc"),
            PathBuf::from("/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc"),
            PathBuf::from("/usr/share/fonts/noto-cjk/NotoSansCJKsc-Regular.otf"),
            PathBuf::from("/usr/share/fonts/opentype/noto/NotoSansCJKsc-Regular.otf"),
            PathBuf::from("/usr/share/fonts/truetype/wqy/wqy-microhei.ttc"),
            PathBuf::from("/usr/share/fonts/truetype/arphic/uming.ttc"),
            PathBuf::from("/usr/share/fonts/TTF/NotoSansCJK-Regular.ttc"),
        ]);
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn fake_font() -> ImChartFont {
        ImChartFont {
            path: PathBuf::from("/tmp/fake-cjk.ttf"),
            bytes: vec![0u8; 8],
            identity: "fake-cjk.ttf|8|0".to_string(),
        }
    }

    /// 失败不写缓存：第一次加载失败后，第二次调用必须重新探测并成功。
    #[test]
    fn font_load_failure_is_not_cached() {
        let cache = FontCache::new();
        let attempts = AtomicUsize::new(0);

        let first = cache.get(|| {
            attempts.fetch_add(1, Ordering::SeqCst);
            Err(anyhow!("no usable system CJK font found"))
        });
        assert!(first.is_err(), "first load fails");
        assert_eq!(attempts.load(Ordering::SeqCst), 1);

        let second = cache.get(|| {
            attempts.fetch_add(1, Ordering::SeqCst);
            Ok(fake_font())
        });
        assert!(
            second.is_ok(),
            "a failed load must not be cached: second call has to re-probe"
        );
        assert_eq!(attempts.load(Ordering::SeqCst), 2);

        // 成功之后才进缓存，不再重复读盘。
        let third = cache.get(|| {
            attempts.fetch_add(1, Ordering::SeqCst);
            Ok(fake_font())
        });
        assert!(third.is_ok());
        assert_eq!(attempts.load(Ordering::SeqCst), 2, "success must be cached");
    }

    /// 并发首次调用单飞：多个线程同时进来，只有一次真加载。
    #[test]
    fn concurrent_first_load_runs_once() {
        let cache = FontCache::new();
        let attempts = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    let loaded = cache.get(|| {
                        attempts.fetch_add(1, Ordering::SeqCst);
                        Ok(fake_font())
                    });
                    assert!(loaded.is_ok());
                });
            }
        });
        assert_eq!(
            attempts.load(Ordering::SeqCst),
            1,
            "concurrent callers must share one load"
        );
    }

    /// 字体是图表出站用例的硬前置：拿不到就失败，不再「没字体也绿」。
    ///
    /// 之前这里对缺字体只打一行 eprintln 就过，CI 机器没装 CJK 字体时整条链
    /// 长期「跳过即绿」。现在 Ubuntu CI 装 `fonts-noto-cjk`，其它机器用
    /// `POINTER_IM_CHART_FONT` 指定字体文件。
    #[test]
    fn loads_a_system_cjk_font_on_this_host() {
        let font = try_load_im_chart_font().unwrap_or_else(|err| {
            panic!(
                "no system CJK font for IM charts: {err:#}\n\
                 install fonts-noto-cjk (Ubuntu CI) or set POINTER_IM_CHART_FONT to a font \
                 whose face 0 has CJK glyphs"
            )
        });
        assert!(!font.bytes.is_empty());
        assert!(font.identity.contains('|'));
        let face = ttf_parser::Face::parse(&font.bytes, 0).unwrap();
        assert!(
            face.glyph_index('中').is_some() || face.glyph_index('人').is_some(),
            "loaded font missing CJK: {}",
            font.path.display()
        );
    }
}
