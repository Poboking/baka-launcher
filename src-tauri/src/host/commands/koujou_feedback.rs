//! 口上资源标签与评价命令（DESIGN.md §22.7，P9-3）。
//!
//! 命令只认 `instanceId` + 目标键/标签 id/评价正文；不接受 URL、任意路径或 JSON 文件落点。
//! 写操作先落本机并排队，立即返回本地状态，不因网络失败阻塞点击。

use super::*;
use crate::engine::koujou_feedback::{
    self, FeedbackLocalReview, FeedbackSchema, FeedbackTargetState, KoujouFeedbackLoadDto,
    KoujouFeedbackReportDto,
};

/// eraTW 实例支持口上反馈（含本地导入）；其余实例写命令报错，读命令返回 `supported:false`。
async fn ensure_eratw(host: &Arc<LauncherHost>, instance_id: &str) -> LauncherResult<()> {
    let layout = host.layout.clone();
    let id = instance_id.to_string();
    let supported = block("launcher_koujou_feedback", move || {
        let instance = store::load_instance(&layout, &id)?;
        Ok(crate::engine::instance::instance_supports_koujou(
            &layout, &instance,
        ))
    })
    .await?;
    if !supported {
        return Err(LauncherErrorDto::new(
            ErrorCode::Internal,
            "当前实例不支持口上反馈",
        ));
    }
    Ok(())
}

fn host_emit(host: &Arc<LauncherHost>) -> crate::engine::EmitFn {
    let host = host.clone();
    std::sync::Arc::new(move |event, payload| host.emit_event(event, payload))
}

#[tauri::command]
pub async fn launcher_koujou_feedback_load(
    state: HostState<'_>,
    instance_id: String,
    force: Option<bool>,
) -> LauncherResult<KoujouFeedbackLoadDto> {
    let host = state.inner().clone();
    let layout = host.layout.clone();
    let id = instance_id.clone();
    let supported = block("launcher_koujou_feedback_load", move || {
        let instance = store::load_instance(&layout, &id)?;
        Ok(crate::engine::instance::instance_supports_koujou(
            &layout, &instance,
        ))
    })
    .await?;
    if !supported {
        return Ok(KoujouFeedbackLoadDto::unsupported());
    }
    koujou_feedback::load_for_ui(
        &host.layout,
        force.unwrap_or(false),
        Some(host_emit(&host)),
        host.koujou_feedback.clone(),
    )
    .await
}

#[tauri::command]
pub async fn launcher_koujou_feedback_set_tags(
    state: HostState<'_>,
    instance_id: String,
    target_key: String,
    tag_ids: Vec<String>,
) -> LauncherResult<FeedbackTargetState> {
    let host = state.inner().clone();
    ensure_eratw(&host, &instance_id).await?;
    let layout = host.layout.clone();
    let runtime = host.koujou_feedback.clone();
    let emit = host_emit(&host);
    block("launcher_koujou_feedback_set_tags", move || {
        koujou_feedback::set_tags(&layout, &runtime, Some(emit), &target_key, &tag_ids)
    })
    .await
}

#[tauri::command]
pub async fn launcher_koujou_feedback_add_custom_tag(
    state: HostState<'_>,
    instance_id: String,
    label: String,
) -> LauncherResult<FeedbackSchema> {
    let host = state.inner().clone();
    ensure_eratw(&host, &instance_id).await?;
    let layout = host.layout.clone();
    block("launcher_koujou_feedback_add_custom_tag", move || {
        koujou_feedback::add_custom_tag(&layout, &label)
    })
    .await
}

#[tauri::command]
pub async fn launcher_koujou_feedback_delete_custom_tag(
    state: HostState<'_>,
    instance_id: String,
    tag_id: String,
) -> LauncherResult<FeedbackSchema> {
    let host = state.inner().clone();
    ensure_eratw(&host, &instance_id).await?;
    let layout = host.layout.clone();
    block("launcher_koujou_feedback_delete_custom_tag", move || {
        koujou_feedback::delete_custom_tag(&layout, &tag_id)
    })
    .await
}

#[tauri::command]
pub async fn launcher_koujou_feedback_submit_review(
    state: HostState<'_>,
    instance_id: String,
    target_key: String,
    body: String,
    client_review_id: Option<String>,
) -> LauncherResult<FeedbackLocalReview> {
    let host = state.inner().clone();
    ensure_eratw(&host, &instance_id).await?;
    let layout = host.layout.clone();
    let runtime = host.koujou_feedback.clone();
    let emit = host_emit(&host);
    block("launcher_koujou_feedback_submit_review", move || {
        koujou_feedback::submit_review(
            &layout,
            &runtime,
            Some(emit),
            &target_key,
            &body,
            client_review_id,
        )
    })
    .await
}

#[tauri::command]
pub async fn launcher_koujou_feedback_edit_review(
    state: HostState<'_>,
    instance_id: String,
    review_id: String,
    body: String,
) -> LauncherResult<FeedbackLocalReview> {
    let host = state.inner().clone();
    ensure_eratw(&host, &instance_id).await?;
    let layout = host.layout.clone();
    let runtime = host.koujou_feedback.clone();
    let emit = host_emit(&host);
    block("launcher_koujou_feedback_edit_review", move || {
        koujou_feedback::edit_review(&layout, &runtime, Some(emit), &review_id, &body)
    })
    .await
}

#[tauri::command]
pub async fn launcher_koujou_feedback_delete_review(
    state: HostState<'_>,
    instance_id: String,
    review_id: String,
) -> LauncherResult<FeedbackLocalReview> {
    let host = state.inner().clone();
    ensure_eratw(&host, &instance_id).await?;
    let layout = host.layout.clone();
    let runtime = host.koujou_feedback.clone();
    let emit = host_emit(&host);
    block("launcher_koujou_feedback_delete_review", move || {
        koujou_feedback::delete_review(&layout, &runtime, Some(emit), &review_id)
    })
    .await
}

#[tauri::command]
pub async fn launcher_koujou_feedback_report_review(
    state: HostState<'_>,
    instance_id: String,
    review_id: String,
    reason: String,
) -> LauncherResult<KoujouFeedbackReportDto> {
    let host = state.inner().clone();
    ensure_eratw(&host, &instance_id).await?;
    let layout = host.layout.clone();
    let runtime = host.koujou_feedback.clone();
    let emit = host_emit(&host);
    block("launcher_koujou_feedback_report_review", move || {
        koujou_feedback::report_review(&layout, &runtime, Some(emit), &review_id, &reason)
    })
    .await
}
