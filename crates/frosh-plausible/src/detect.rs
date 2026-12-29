use std::collections::HashSet;

use poem::http::{HeaderMap, Method, StatusCode, header};
use url::Url;

pub const DEFAULT_DOWNLOAD_EXTS: &[&str] = &[
    "pdf", "xlsx", "docx", "txt", "rtf", "csv", "exe", "key", "pps", "ppt", "pptx", "7z", "pkg",
    "rar", "gz", "zip", "avi", "mov", "mp4", "mpeg", "wmv", "midi", "mp3", "wav", "wma", "dmg",
];

pub fn default_download_extensions() -> HashSet<String> {
    DEFAULT_DOWNLOAD_EXTS
        .iter()
        .map(|ext| (*ext).to_owned())
        .collect()
}

// [spec:frosh:req:plausible.tracker-and-detect]
pub fn should_pageview(method: &Method, status: StatusCode, headers: &HeaderMap) -> bool {
    if method != Method::GET || !status.is_success() {
        return false;
    }
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.to_ascii_lowercase().starts_with("text/html"))
}

// [spec:frosh:req:plausible.tracker-and-detect]
pub fn is_download(
    method: &Method,
    url: &str,
    status: StatusCode,
    headers: &HeaderMap,
    extensions: Option<&HashSet<String>>,
) -> bool {
    if method != Method::GET || !status.is_success() {
        return false;
    }
    if let Some(disp) = headers
        .get(header::CONTENT_DISPOSITION)
        .and_then(|v| v.to_str().ok())
        && disp
            .split(';')
            .any(|segment| segment.trim().eq_ignore_ascii_case("attachment"))
    {
        return true;
    }
    let pathname = Url::parse(url)
        .map(|parsed| parsed.path().to_owned())
        .unwrap_or_else(|_| {
            let no_query = url.split('?').next().unwrap_or(url);
            no_query.split('#').next().unwrap_or(no_query).to_owned()
        });
    let segment = pathname.rsplit('/').next().unwrap_or("");
    let Some((_, raw_ext)) = segment.rsplit_once('.') else {
        return false;
    };
    let ext = raw_ext.to_ascii_lowercase();
    match extensions {
        Some(custom) => custom.contains(&ext),
        None => DEFAULT_DOWNLOAD_EXTS.contains(&ext.as_str()),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use poem::http::{HeaderMap, HeaderValue, Method, StatusCode};

    use super::{DEFAULT_DOWNLOAD_EXTS, is_download, should_pageview};

    fn headers_with(key: &'static str, value: &'static str) -> HeaderMap {
        let mut map = HeaderMap::new();
        map.insert(key, HeaderValue::from_static(value));
        map
    }

    // [spec:frosh:req:plausible.tracker-and-detect/test]
    #[test]
    fn pageview_and_download_detection_rules() -> Result<(), String> {
        struct Report {
            html_get: bool,
            html_post: bool,
            json_get: bool,
            redirect_html: bool,
            not_found_html: bool,
            attachment: bool,
            pdf_ext: bool,
            upper_zip: bool,
            unknown_ext: bool,
            post_pdf: bool,
            not_found_pdf: bool,
            custom_iso: bool,
            custom_rejects_pdf: bool,
            has_core_exts: bool,
        }

        fn produce() -> Report {
            let html = headers_with("content-type", "text/html; charset=utf-8");
            let json = headers_with("content-type", "application/json");
            let attach = headers_with("content-disposition", "attachment; filename=\"r.bin\"");
            let empty = HeaderMap::new();
            let custom: HashSet<String> = ["iso".to_owned()].into_iter().collect();
            Report {
                html_get: should_pageview(&Method::GET, StatusCode::OK, &html),
                html_post: should_pageview(&Method::POST, StatusCode::OK, &html),
                json_get: should_pageview(&Method::GET, StatusCode::OK, &json),
                redirect_html: should_pageview(&Method::GET, StatusCode::FOUND, &html),
                not_found_html: should_pageview(&Method::GET, StatusCode::NOT_FOUND, &html),
                attachment: is_download(
                    &Method::GET,
                    "http://x/report",
                    StatusCode::OK,
                    &attach,
                    None,
                ),
                pdf_ext: is_download(
                    &Method::GET,
                    "http://x/docs/report.pdf",
                    StatusCode::OK,
                    &empty,
                    None,
                ),
                upper_zip: is_download(
                    &Method::GET,
                    "http://x/file.ZIP",
                    StatusCode::OK,
                    &empty,
                    None,
                ),
                unknown_ext: is_download(
                    &Method::GET,
                    "http://x/file.xyz",
                    StatusCode::OK,
                    &empty,
                    None,
                ),
                post_pdf: is_download(
                    &Method::POST,
                    "http://x/file.pdf",
                    StatusCode::OK,
                    &empty,
                    None,
                ),
                not_found_pdf: is_download(
                    &Method::GET,
                    "http://x/file.pdf",
                    StatusCode::NOT_FOUND,
                    &empty,
                    None,
                ),
                custom_iso: is_download(
                    &Method::GET,
                    "http://x/file.iso",
                    StatusCode::OK,
                    &empty,
                    Some(&custom),
                ),
                custom_rejects_pdf: is_download(
                    &Method::GET,
                    "http://x/file.pdf",
                    StatusCode::OK,
                    &empty,
                    Some(&custom),
                ),
                has_core_exts: ["pdf", "xlsx", "docx", "zip", "mp4", "mp3", "dmg"]
                    .into_iter()
                    .all(|ext| DEFAULT_DOWNLOAD_EXTS.contains(&ext)),
            }
        }

        fn assert_report(
            Report {
                html_get,
                html_post,
                json_get,
                redirect_html,
                not_found_html,
                attachment,
                pdf_ext,
                upper_zip,
                unknown_ext,
                post_pdf,
                not_found_pdf,
                custom_iso,
                custom_rejects_pdf,
                has_core_exts,
            }: Report,
        ) -> Result<(), String> {
            if !html_get || html_post || json_get || redirect_html || not_found_html {
                return Err(format!(
                    "should_pageview failed: get={html_get} post={html_post} json={json_get} 302={redirect_html} 404={not_found_html}"
                ));
            }
            if !attachment || !pdf_ext || !upper_zip || unknown_ext || post_pdf || not_found_pdf {
                return Err(format!(
                    "is_download failed: attach={attachment} pdf={pdf_ext} zip={upper_zip} xyz={unknown_ext} post={post_pdf} 404={not_found_pdf}"
                ));
            }
            if !custom_iso || custom_rejects_pdf || !has_core_exts {
                return Err(format!(
                    "extension set failed: iso={custom_iso} pdf={custom_rejects_pdf} core={has_core_exts}"
                ));
            }
            Ok(())
        }

        assert_report(produce())
    }
}
