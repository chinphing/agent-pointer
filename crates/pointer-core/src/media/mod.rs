pub mod access;
pub mod apply;
pub mod attachment_lookup;
pub mod audio;
pub mod capabilities;
pub mod chart_render_context;
pub mod dashscope_audio;
pub mod dashscope_video;
pub mod delegation;
pub mod deps_hint;
pub mod exec;
pub mod ffmpeg;
pub mod filename;
pub mod image_dir;
pub mod jpeg_vision;
pub mod layout;
pub mod manifest;
pub mod media_marker;
pub mod media_ref;
pub mod office;
pub mod oss;
pub mod outbound_reply;
pub mod path_hint;
pub mod pdf;
pub mod pdf_render;
pub mod public_download;
pub mod reply_attachments;
pub mod resolve;
pub mod retry;
pub mod store;
pub mod token;
pub mod understand;
pub mod video;

pub use access::is_user_filesystem_path;
pub use apply::apply_media_to_history;
pub use attachment_lookup::{
    conversation_user_attachments, find_attachment_by_id, find_attachment_by_media_ref,
};
pub use capabilities::{model_supports_audio_transcription, model_supports_vision};
pub use chart_render_context::{
    append_chart_render_api_context, format_chart_render_api_manifest, CHART_RENDER_MARKER,
};
pub use delegation::{
    collect_recent_user_attachments, format_delegation_attachments_block,
    merge_attachments_into_context, parse_attachment_specs_from_args, resolve_attachment_specs,
    AttachmentRefSpec,
};
pub use ffmpeg::{ffmpeg_available, probe_ffmpeg_tools, FfmpegToolProbe, FfmpegToolStatus};
pub use filename::{
    merge_inbound_filename, normalize_inbound_filename, recovery_mode_for_filename,
    RecoveryPathMode,
};
pub use image_dir::{
    format_image_dir_scope_notice, format_multi_refs_scope_notice, list_image_files_in_dir,
    ImageDirRange, DEFAULT_IMAGE_BATCH, MAX_IMAGES_PER_CALL,
};
pub use manifest::{
    append_delivered_attachments_api_context, append_user_attachments_api_context,
    attachment_summaries_json, attachment_summary_json, format_delivered_attachments_api_manifest,
    format_user_attachments_api_manifest, ATTACHMENT_NEEDS_INTENT_MARKER,
    DELIVERED_ATTACHMENTS_MARKER, USER_ATTACHMENTS_MARKER,
};
pub use media_marker::{
    ensure_user_content_media_markers, format_media_marker, format_media_markers_for_attachments,
    rewrite_media_markers_with_attachment_ids, split_attachment_id_query, ATTACHMENT_ID_QUERY_KEY,
};
pub use media_ref::{read_media_ref_bytes, resolve_media_ref};
pub use oss::{
    delete_temp_object, resolve_media_oss_config, upload_composer_video_bytes,
    upload_composer_video_from_path, upload_temp_video, ComposerVideoUploadResult, OssTempVideo,
};
pub use outbound_reply::{
    im_outbound_reply_source, reply_media_source, split_reply_media, strip_outbound_media_markers,
};
pub use path_hint::{
    append_attachment_paths, append_recovery_paths, attachment_path_lines,
    attachment_recovery_path_lines, MEDIA_URI_SCHEME,
};
pub use pdf::{
    extract_pdf_page_images_base64, extract_pdf_page_images_base64_range, format_pdf_scope_notice,
    pdf_page_count, PdfPageRange, DEFAULT_PDF_PAGE_END, MAX_PDF_PAGES_PER_CALL,
};
pub use pdf_render::pdfium_render_available;
pub use public_download::{
    configured_ttl_secs, issue_download_token, issue_download_url, public_download_base_url,
    verify_and_resolve_download, VerifiedPublicDownload, DEFAULT_TTL_SECS,
    PUBLIC_DOWNLOAD_MAX_BYTES,
};
pub use reply_attachments::attachments_from_reply_paths;
pub use resolve::{is_storage_rel_path, resolve_local_media_path};
pub use store::{
    chat_media_body_in_env, chat_media_file_meta, chat_media_ref_file_meta,
    composer_attachment_max_bytes,
    ensure_composer_attachment_size, is_app_data_subtree_rel, media_abs_path, media_abs_path_for,
    media_path_in_env, media_ref_body_in_env, media_ref_env_path, path_is_under_app_data,
    read_chat_media_preview_in_env,
    read_media_bytes, read_media_ref_preview, read_media_ref_preview_in_env, save_attachment_bytes,
    save_attachment_bytes_in, save_attachment_from_path, save_attachment_from_path_in,
    MEDIA_REF_ENV_DOWNLOAD_MAX_BYTES, MEDIA_REF_ENV_PREVIEW_MAX_BYTES,
};
pub use understand::{
    describe_image_with_model, describe_images_with_model, describe_pdf_pages_with_model,
    describe_video_with_model, transcribe_audio_with_model,
};
pub use video::{
    clip_video_for_range, download_video_from_url, extract_video_frame_base64s,
    extract_video_frame_base64s_with_range, extract_video_frames_with_range,
    format_video_scope_notice, format_video_shrink_notice, is_video_file_name,
    max_raw_bytes_for_native_video_api, prepare_video_bytes_for_range, probe_video_duration,
    probe_video_duration_at,
    remux_video_faststart, shrink_video_to_max, video_data_url_encoded_len,
    video_mime_from_file_name, VideoShrinkReport, VideoTimeRange, COMPOSER_VIDEO_ADVISORY_BYTES,
    DEFAULT_FRAMES_PER_SECOND, MAX_VIDEO_API_BASE64_BYTES, MAX_VIDEO_BYTES,
    MAX_VISION_FRAMES_PER_CALL,
};
