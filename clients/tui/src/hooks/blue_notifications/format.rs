//! Conversation and review text for monitor notifications.

use indexmap::IndexMap;

use super::{BlueEvidence, BlueNotification, BluePayload};
use crate::js;
use crate::utils::blue_text::blue_display_text;

fn sequences(values: Option<&Vec<f64>>) -> String {
    let values = values.map(Vec::as_slice).unwrap_or_default();
    if values.is_empty() {
        return "?".into();
    }
    let shown: Vec<String> = values
        .iter()
        .take(8)
        .map(|value| js::number(*value))
        .collect();
    format!(
        "{}{}",
        shown.join(", "),
        if values.len() > 8 { ", …" } else { "" }
    )
}

fn counters(values: Option<&IndexMap<String, f64>>) -> String {
    let entries = values.into_iter().flatten().take(8);
    let shown: Vec<String> = entries
        .map(|(name, count)| format!("{}={}", blue_display_text(name, 64), js::number(*count)))
        .collect();
    shown.join(", ")
}

fn number(value: Option<f64>) -> String {
    value.map_or_else(|| "?".into(), js::number)
}

fn severity(payload: &BluePayload) -> String {
    payload
        .severity
        .as_deref()
        .unwrap_or("unknown")
        .to_uppercase()
}

fn request(evidence: &BlueEvidence) -> String {
    let parts: Vec<&str> = [&evidence.method, &evidence.uri]
        .into_iter()
        .flatten()
        .map(String::as_str)
        .filter(|part| !part.is_empty())
        .collect();
    parts.join(" ")
}

/// One conversation line for a notification.
pub fn format_blue_notification(notification: &BlueNotification, language: &str) -> String {
    let payload = &notification.payload;
    let id = blue_display_text(&payload.id, 128);
    if language.to_lowercase().starts_with("ko") {
        return korean(notification, &id);
    }
    let text = blue_display_text(payload.analysis.as_deref().unwrap_or_default(), 400);
    let long = payload
        .analysis
        .as_deref()
        .is_some_and(|analysis| js::len(analysis) > 400);
    let analysis = if long {
        format!("{text} (/alerts)")
    } else {
        text
    };
    match notification.kind {
        "coverage_gap" => coverage_gap(payload),
        "coverage_restored" => {
            "[Blue Cell] Collector responded again. Previous coverage gaps cannot be assumed absent.".into()
        }
        "watch_alert" => {
            let events = sequences(payload.evidence.as_ref().and_then(|evidence| evidence.event_seqs.as_ref()));
            let assessment =
                if analysis.is_empty() { String::new() } else { format!("\n  Assessment: {analysis}") };
            format!("[Blue Cell] {} standing-watch alert. Evidence events {events}, incident {id}.{assessment}", severity(payload))
        }
        "watch_error" => format!(
            "[Blue Cell] events {}–{} –AI watch failed. {}",
            number(payload.start_seq),
            number(payload.end_seq),
            payload.error.as_deref().unwrap_or("Check the watch state.")
        ),
        "assessment" if analysis.is_empty() => {
            format!("[Blue Cell investigation] incident {id}: assessment ready. /alerts for details.")
        }
        "assessment" => format!("[Blue Cell investigation] incident {id}: {analysis}"),
        "analysis_error" => format!(
            "[Blue Cell] incident {id} automatic investigation did not complete. Retry with /blue analyze."
        ),
        _ => detection(payload, &id),
    }
}

fn coverage_gap(payload: &BluePayload) -> String {
    match payload.reason.as_deref() {
        Some("collector_restarted") => "[Blue Cell] Collector restarted. Review the persisted collection counters and recent target events for observation continuity.".into(),
        Some("receiver_state_replaced") => "[Blue Cell] Receiver store was replaced or reset. Verify the continuity of prior observations.".into(),
        Some("collector_data_loss") => {
            let counters = counters(payload.counters.as_ref());
            let detail = if counters.is_empty() { "See /blue metrics for details.".into() } else { counters };
            format!("[Blue Cell] Coverage gap: the collection pipeline dropped records. {detail} The absence of attacks in this window cannot be established.")
        }
        _ => "[Blue Cell] Coverage gap: the target log collector or receiver is not responding. Check /blue status.".into(),
    }
}

fn detection(payload: &BluePayload, id: &str) -> String {
    let evidence = payload.evidence.clone().unwrap_or_default();
    let head = format!(
        "[Blue Cell] {} {} detection.",
        severity(payload),
        payload.rule_id.as_deref().unwrap_or("detection")
    );
    if let Some(excerpt) = evidence
        .message_excerpt
        .as_deref()
        .filter(|text| !text.is_empty())
    {
        let excerpt = js::slice(excerpt, 0, 100);
        return format!(
            "{head} Target log: {excerpt} incident {id}. Real impact under investigation."
        );
    }
    let request = request(&evidence);
    let request = if request.is_empty() {
        "unknown"
    } else {
        &request
    };
    let status = number(evidence.status);
    format!(
        "{head} Request {request}, HTTP {status}, incident {id}. Real impact under investigation."
    )
}

fn korean_gap(reason: Option<&str>) -> &'static str {
    match reason {
        Some("collector_restarted") => {
            "수집기가 재시작되었습니다. 수집 카운터와 최근 이벤트의 연속성을 확인하세요."
        }
        Some("receiver_state_replaced") => {
            "수신 저장소가 교체되거나 초기화되었습니다. 이전 관측 기록의 연속성을 확인하세요."
        }
        Some("collector_data_loss") => {
            "수집 과정에서 기록이 유실되었습니다. /blue metrics에서 확인하세요. 이 구간에 공격이 없었다고 판단할 수 없습니다."
        }
        _ => "수집기 또는 수신기가 응답하지 않습니다. /blue status에서 확인하세요.",
    }
}

fn korean(notification: &BlueNotification, id: &str) -> String {
    let payload = &notification.payload;
    match notification.kind {
        "coverage_gap" => {
            let reason = korean_gap(payload.reason.as_deref());
            format!("[Blue Cell] 관측 공백: {reason}")
        }
        "coverage_restored" => {
            "[Blue Cell] 수집기가 다시 응답합니다. 이전 관측 공백은 여전히 확인이 필요합니다."
                .into()
        }
        "watch_alert" => {
            let events = sequences(
                payload
                    .evidence
                    .as_ref()
                    .and_then(|evidence| evidence.event_seqs.as_ref()),
            );
            format!(
                "[Blue Cell] {} 상시 감시 경보. 근거 이벤트 {events}, 사건 {id}.",
                severity(payload)
            )
        }
        "watch_error" => format!(
            "[Blue Cell] 이벤트 {}–{} AI 감시 실패. {}",
            number(payload.start_seq),
            number(payload.end_seq),
            payload
                .error
                .as_deref()
                .unwrap_or("감시 상태를 확인하세요.")
        ),
        "assessment" => {
            format!("[Blue Cell 조사] 사건 {id}: 평가가 준비되었습니다. /alerts에서 확인하세요.")
        }
        "analysis_error" => format!(
            "[Blue Cell] 사건 {id}의 자동 조사가 완료되지 않았습니다. /blue analyze로 다시 시도하세요."
        ),
        _ => {
            let evidence = payload.evidence.clone().unwrap_or_default();
            let detail = match &evidence.message_excerpt {
                Some(excerpt) => js::slice(excerpt, 0, 100),
                None => request(&evidence),
            };
            let rule = payload.rule_id.as_deref().unwrap_or("탐지");
            format!(
                "[Blue Cell] {} {rule} 감지. {detail} 사건 {id}. 실제 영향은 조사 중입니다.",
                severity(payload)
            )
        }
    }
}

fn evidence_lines(evidence: &BlueEvidence) -> Vec<String> {
    let mut lines = Vec::new();
    let events = evidence.event_seqs.as_ref();
    if events.is_some_and(|values| !values.is_empty()) {
        lines.push(format!("  Evidence events: {}", sequences(events)));
    }
    let request = request(evidence);
    if !request.is_empty() || evidence.status.is_some() {
        let request = if request.is_empty() {
            "unknown"
        } else {
            &request
        };
        lines.push(format!(
            "  Observed request: {request} · HTTP {}",
            number(evidence.status)
        ));
    }
    lines
}

/// Every retained field, for `/alerts` and the incident review.
pub fn format_blue_notification_details(notification: &BlueNotification) -> String {
    let payload = &notification.payload;
    let evidence = payload.evidence.clone().unwrap_or_default();
    let mut lines = vec![format!(
        "#{} · {}",
        notification.seq,
        notification.kind.replace('_', " ")
    )];
    if payload.start_seq.is_some() || payload.end_seq.is_some() {
        lines.push(format!(
            "  Event window: {}–{}",
            number(payload.start_seq),
            number(payload.end_seq)
        ));
    }
    lines.extend(evidence_lines(&evidence));
    let counters = payload
        .counters
        .as_ref()
        .map(|values| counters(Some(values)));
    for (label, value) in [
        ("Log excerpt", evidence.message_excerpt.as_ref()),
        ("Assessment", payload.analysis.as_ref()),
        ("Reason", payload.reason.as_ref()),
        ("Error", payload.error.as_ref()),
    ] {
        if let Some(value) = value.filter(|value| !value.is_empty()) {
            lines.push(format!("  {label}: {value}"));
        }
    }
    lines.extend(counters.map(|counters| format!("  Counters: {counters}")));
    lines.join("\n")
}
