mod billing;
mod dashscope;
mod models;
mod reference_image;
mod save;
mod volcengine;

pub use reference_image::{
    resolve_reference_image_for_api, resolve_reference_image_for_api_in_env,
};

pub use billing::{GenerationBillingMode, GenerationUsage};
pub use dashscope::{GenerationArtifact, ImageGenerateRequest, VideoGenerateRequest};
pub use models::{
    dashscope_aigc_origin, dashscope_multimodal_image_url, find_volcengine_provider,
    resolve_generation_config, GenerationKind, ResolvedGenerationConfig,
    DOUBAO_DEFAULT_IMAGE_MODEL, DOUBAO_DEFAULT_VIDEO_MODEL, QWEN_DEFAULT_IMAGE_MODEL,
    QWEN_DEFAULT_VIDEO_MODEL,
};

use anyhow::Result;
use tokio_util::sync::CancellationToken;

use crate::models::ModelSettings;

pub async fn generate_image(
    settings: &ModelSettings,
    conversation_id: &str,
    run_id: &str,
    req: &ImageGenerateRequest,
    cancel: CancellationToken,
) -> Result<GenerationArtifact> {
    let cfg = resolve_generation_config(settings, GenerationKind::Image)?;
    if volcengine::route_volcengine(&cfg) {
        volcengine::generate_image_volcengine(&cfg, conversation_id, run_id, req, cancel).await
    } else {
        dashscope::generate_image_dashscope(&cfg, conversation_id, run_id, req, cancel).await
    }
}

pub async fn generate_video(
    settings: &ModelSettings,
    conversation_id: &str,
    run_id: &str,
    req: &VideoGenerateRequest,
    cancel: CancellationToken,
) -> Result<GenerationArtifact> {
    let cfg = resolve_generation_config(settings, GenerationKind::Video)?;
    if volcengine::route_volcengine(&cfg) {
        volcengine::generate_video_volcengine(&cfg, conversation_id, run_id, req, cancel).await
    } else {
        dashscope::generate_video_dashscope(&cfg, conversation_id, run_id, req, cancel).await
    }
}

pub fn format_generation_tool_result(
    artifact: &GenerationArtifact,
    kind: GenerationKind,
    conversation_id: &str,
) -> String {
    let count = if artifact.storage_rels.is_empty() {
        artifact.local_paths.len()
    } else {
        artifact.storage_rels.len()
    };
    let summary = match kind {
        GenerationKind::Image => {
            if count == 1 {
                "图片已生成。".to_string()
            } else {
                format!("已生成 {count} 张图片。")
            }
        }
        GenerationKind::Video => {
            if count == 1 {
                "视频已生成，可直接播放或下载。".to_string()
            } else {
                format!("已生成 {count} 个视频，可直接播放或下载。")
            }
        }
    };
    let mut lines = vec![summary];
    let sources: Vec<&str> = if artifact.storage_rels.is_empty() {
        artifact.local_paths.iter().map(String::as_str).collect()
    } else {
        artifact.storage_rels.iter().map(String::as_str).collect()
    };
    for raw in sources {
        let raw = raw.trim();
        if raw.is_empty() {
            continue;
        }
        // 存储相对键（`data:` / `home:`）直接作为 MEDIA 路径：本地与容器都按会话
        // 卷根解析，不落成宿主/容器绝对路径。
        if crate::user_data_paths::UserRelPath::decode(raw).is_ok() {
            lines.push(format!("MEDIA:{raw}"));
            continue;
        }
        match crate::media::store::model_visible_path(conversation_id, raw) {
            Ok(path) => lines.push(format!("MEDIA:{path}")),
            Err(error) => {
                log::warn!(
                    "generation tool result: session path unavailable conversation={conversation_id}: {error:#}"
                );
            }
        }
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn artifact(local: &str, rel: Option<&str>) -> GenerationArtifact {
        GenerationArtifact {
            local_paths: vec![local.to_string()],
            storage_rels: rel.into_iter().map(str::to_string).collect(),
            model: "m".into(),
            provider: "p".into(),
            usage: GenerationUsage::per_image(1),
        }
    }

    fn artifact_many(locals: &[&str], rels: &[&str]) -> GenerationArtifact {
        GenerationArtifact {
            local_paths: locals.iter().map(|s| s.to_string()).collect(),
            storage_rels: rels.iter().map(|s| s.to_string()).collect(),
            model: "m".into(),
            provider: "p".into(),
            usage: GenerationUsage::per_image(rels.len() as u32),
        }
    }

    #[test]
    fn generation_tool_result_uses_relative_storage_key_without_provider_or_model() {
        let id = format!("gen-path-{}", uuid::Uuid::new_v4());
        let inner = std::sync::Arc::new(crate::env::docker::DockerEnv::fake_for_tests("gen-path"));
        crate::env::session_env::remember_env_for_test(&id, inner);
        let text = format_generation_tool_result(
            &artifact(
                "/private/tmp/pointer-chat-verify/docker-data/users/u/data/a.png",
                Some("data:attachments/conv/a.png"),
            ),
            GenerationKind::Image,
            &id,
        );
        assert_eq!(
            text,
            "图片已生成。\nMEDIA:data:attachments/conv/a.png",
            "{text}"
        );
        assert!(!text.contains("pointer-chat-verify"), "{text}");
        assert!(!text.contains("p/m"), "{text}");
        assert!(!text.contains(" with "), "{text}");
    }

    #[test]
    fn generation_tool_result_local_relative_media_resolves() {
        use std::fs;
        let tmp = tempfile::tempdir().expect("tmp");
        let home = tmp.path().join("home");
        let data = tmp.path().join("data");
        let workspace = data.join("workspaces");
        for dir in [&home, &data, &workspace] {
            fs::create_dir_all(dir).expect("dir");
        }
        let rel = "data:attachments/conv-gen-local/abc123abc123_gen.png";
        let file = data.join("attachments/conv-gen-local/abc123abc123_gen.png");
        fs::create_dir_all(file.parent().expect("parent")).expect("dir");
        fs::write(&file, b"png-bytes").expect("write");

        let session = crate::env::SessionEnv::open_roots("u:gen-local", &home, &data, &workspace)
            .expect("session");
        let _guard = crate::env::EnvironmentGuard::enter(session);
        let text = format_generation_tool_result(
            &artifact(&file.display().to_string(), Some(rel)),
            GenerationKind::Image,
            "conv-gen-local",
        );
        assert_eq!(text, format!("图片已生成。\nMEDIA:{rel}"), "{text}");
        let resolved = crate::media::resolve_local_media_path(rel).expect("rel resolves");
        assert_eq!(fs::read(&resolved).expect("read"), b"png-bytes");
    }

    #[test]
    fn generation_tool_result_container_relative_media_resolves() {
        use std::fs;
        let tmp = tempfile::tempdir().expect("tmp");
        let env = crate::test_support::GuestMappedEnv::new(tmp.path());
        let session = env.into_session("u-gen-container", "conv-gen-container");
        let _guard = crate::env::EnvironmentGuard::enter(session);
        let rel = "data:attachments/conv-gen-container/def456def456_gen.mp4";
        let host_file = tmp
            .path()
            .join(".pointer/attachments/conv-gen-container/def456def456_gen.mp4");
        fs::create_dir_all(host_file.parent().expect("parent")).expect("dir");
        fs::write(&host_file, b"mp4-bytes").expect("write");

        let text = format_generation_tool_result(
            &artifact(
                "/home/pointer/.pointer/attachments/conv-gen-container/def456def456_gen.mp4",
                Some(rel),
            ),
            GenerationKind::Video,
            "conv-gen-container",
        );
        assert_eq!(
            text,
            format!("视频已生成，可直接播放或下载。\nMEDIA:{rel}"),
            "{text}"
        );
        assert!(!text.contains("/home/pointer"), "{text}");
        let resolved = crate::media::resolve_local_media_path(rel).expect("rel resolves");
        assert!(
            resolved.starts_with("/home/pointer/.pointer/attachments/conv-gen-container"),
            "{}",
            resolved.display()
        );
        let read_back = crate::env::current_session()
            .expect("session")
            .environment()
            .read_file(&resolved)
            .expect("read");
        assert_eq!(read_back, b"mp4-bytes");
    }

    #[test]
    fn generation_tool_result_multiple_counts() {
        let images = format_generation_tool_result(
            &artifact_many(
                &["/tmp/a.png", "/tmp/b.png"],
                &["data:attachments/conv/a.png", "data:attachments/conv/b.png"],
            ),
            GenerationKind::Image,
            "conv",
        );
        assert_eq!(
            images,
            "已生成 2 张图片。\nMEDIA:data:attachments/conv/a.png\nMEDIA:data:attachments/conv/b.png",
            "{images}"
        );
        let videos = format_generation_tool_result(
            &artifact_many(
                &["/tmp/a.mp4", "/tmp/b.mp4"],
                &["data:attachments/conv/a.mp4", "data:attachments/conv/b.mp4"],
            ),
            GenerationKind::Video,
            "conv",
        );
        assert!(
            videos.starts_with("已生成 2 个视频，可直接播放或下载。\n"),
            "{videos}"
        );
    }

    #[test]
    fn generation_tool_result_omits_unmapped_host_path() {
        let text = format_generation_tool_result(
            &artifact("/etc/passwd", None),
            GenerationKind::Image,
            "no-such-generation-conversation",
        );
        assert_eq!(text, "图片已生成。", "{text}");
        assert!(!text.contains("/etc/passwd"), "{text}");
        assert!(!text.contains("MEDIA:"), "{text}");
    }
}
