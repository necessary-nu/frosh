use std::ops::Range;

/// What a `Range` header asks for of a file with a known length.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RequestedPart {
    Whole,
    Bytes(Range<u64>),
    OutOfBounds,
}

impl RequestedPart {
    /// A header that is invalid, in another unit or asks for several ranges
    /// stands for the whole file: a server may ignore any `Range`.
    // [spec:frosh:req:assets.range-requests]
    pub(crate) fn parse(header: &str, len: u64) -> Self {
        let Some((unit, range)) = header.split_once('=') else {
            return Self::Whole;
        };
        let Some((first, last)) = range.trim().split_once('-') else {
            return Self::Whole;
        };
        if !unit.trim().eq_ignore_ascii_case("bytes") {
            return Self::Whole;
        }
        let bytes = match (position(first), position(last)) {
            (Some(first), Some(last)) if first <= last => first..len.min(last.saturating_add(1)),
            (Some(first), None) if last.is_empty() => first..len,
            (None, Some(count)) if first.is_empty() => len.saturating_sub(count)..len,
            _ => return Self::Whole,
        };
        if bytes.is_empty() {
            Self::OutOfBounds
        } else {
            Self::Bytes(bytes)
        }
    }
}

/// A number too large for `u64` is past the end of any file.
fn position(digits: &str) -> Option<u64> {
    let is_number = !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit());
    is_number.then(|| digits.parse().unwrap_or(u64::MAX))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::Write;

    use poem::http::{HeaderName, Method, header};

    use super::RequestedPart;
    use crate::{App, EmbeddedAssets, content_hash, static_files, static_files_embedded};

    // [spec:frosh:req:assets.range-requests/test]
    #[test]
    fn range_headers_name_parts_of_a_file() -> Result<(), String> {
        const LEN: u64 = 100;

        struct Report {
            parsed: Vec<(&'static str, RequestedPart, RequestedPart)>,
        }

        fn produce() -> Report {
            use RequestedPart::{Bytes, OutOfBounds, Whole};
            let parsed = [
                ("bytes=0-0", Bytes(0..1)),
                ("bytes=10-19", Bytes(10..20)),
                ("Bytes= 10-19 ", Bytes(10..20)),
                ("bytes=90-", Bytes(90..100)),
                ("bytes=90-500", Bytes(90..100)),
                ("bytes=0-99999999999999999999999", Bytes(0..100)),
                ("bytes=-10", Bytes(90..100)),
                ("bytes=-500", Bytes(0..100)),
                ("bytes=100-", OutOfBounds),
                ("bytes=99999999999999999999999-", OutOfBounds),
                ("bytes=-0", OutOfBounds),
                ("bytes=20-10", Whole),
                ("bytes=0-1,5-6", Whole),
                ("bytes=+1-5", Whole),
                ("bytes=-", Whole),
                ("bytes=a-b", Whole),
                ("bytes=5", Whole),
                ("lines=0-1", Whole),
                ("", Whole),
            ]
            .map(|(header, expected)| (header, expected, RequestedPart::parse(header, LEN)));
            Report {
                parsed: parsed.to_vec(),
            }
        }

        fn assert_report(Report { parsed }: Report) -> Result<(), String> {
            for (header, expected, actual) in parsed {
                if actual != expected {
                    return Err(format!("{header:?} is {expected:?}, not {actual:?}"));
                }
            }
            Ok(())
        }

        assert_report(produce())
    }

    #[derive(Clone, Debug, PartialEq)]
    struct Served {
        status: u16,
        range: Option<String>,
        encoding: Option<String>,
        accept_ranges: Option<String>,
        cache_control: Option<String>,
        body: Vec<u8>,
    }

    /// The answers to each request from disk, then from embedded assets.
    async fn serve(
        name: &str,
        content: &[u8],
        requests: &[(Method, &[(HeaderName, &str)])],
    ) -> Vec<Served> {
        let mut brotli = Vec::new();
        brotli::CompressorWriter::new(&mut brotli, 4096, 5, 18)
            .write_all(content)
            .unwrap();
        let hash = content_hash(content);
        let dir = std::env::temp_dir().join(format!("frosh-{name}-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("notes.txt"), content).unwrap();
        fs::write(dir.join("notes.txt.br"), &brotli).unwrap();
        let embedded = EmbeddedAssets::default()
            .insert("notes.txt", content.to_vec().leak())
            .insert("notes.txt.br", brotli.leak());

        let mut answers = Vec::new();
        for middleware in [static_files(&dir), static_files_embedded(embedded)] {
            let client = App::<()>::new().with(middleware).test_client();
            for (method, headers) in requests {
                let path = format!("/notes.txt?__frosh={hash}");
                let request = client.request(method.clone(), path);
                let request = headers.iter().fold(request, |request, (name, value)| {
                    request.header(name, *value)
                });
                let response = request.send().await.0;
                let read = |name| response.header(name).map(str::to_owned);
                answers.push(Served {
                    status: response.status().as_u16(),
                    range: read(header::CONTENT_RANGE),
                    encoding: read(header::CONTENT_ENCODING),
                    accept_ranges: read(header::ACCEPT_RANGES),
                    cache_control: read(header::CACHE_CONTROL),
                    body: response.into_body().into_vec().await.unwrap(),
                });
            }
        }
        let _ = fs::remove_dir_all(&dir);
        answers
    }

    fn numbered_lines() -> Vec<u8> {
        let lines = (0..20_000).map(|line| format!("line {line}\n"));
        lines.collect::<String>().into_bytes()
    }

    // [spec:frosh:req:assets.range-requests/test]
    #[tokio::test]
    async fn a_range_gets_the_file_itself() -> Result<(), String> {
        struct Report {
            content: Vec<u8>,
            short: Vec<Served>,
            several_chunks: Vec<Served>,
            past_the_end: Vec<Served>,
        }

        async fn produce() -> Report {
            let content = numbered_lines();
            let accept = (header::ACCEPT_ENCODING, "br, gzip");
            let answers = serve(
                "ranges",
                &content,
                &[
                    (Method::GET, &[accept.clone(), (header::RANGE, "bytes=5-9")]),
                    (
                        Method::GET,
                        &[accept.clone(), (header::RANGE, "bytes=1000-")],
                    ),
                    (Method::GET, &[accept, (header::RANGE, "bytes=9999999-")]),
                ],
            )
            .await;
            let nth = |n: usize| vec![answers[n].clone(), answers[n + 3].clone()];
            Report {
                content,
                short: nth(0),
                several_chunks: nth(1),
                past_the_end: nth(2),
            }
        }

        fn assert_report(
            Report {
                content,
                short,
                several_chunks,
                past_the_end,
            }: Report,
        ) -> Result<(), String> {
            let len = content.len();
            for (answers, part) in [(short, 5..10), (several_chunks, 1000..len)] {
                let expected = Served {
                    status: 206,
                    range: Some(format!("bytes {}-{}/{len}", part.start, part.end - 1)),
                    encoding: None,
                    accept_ranges: Some("bytes".to_owned()),
                    cache_control: Some("public, max-age=31536000, immutable".to_owned()),
                    body: content[part].to_vec(),
                };
                if answers.iter().any(|answer| *answer != expected) {
                    let got: Vec<_> = answers.iter().map(|a| (a.status, &a.range)).collect();
                    return Err(format!("expected {:?}, got {got:?}", expected.range));
                }
            }
            for answer in past_the_end {
                let range = answer.range.as_deref();
                if answer.status != 416 || range != Some(&format!("bytes */{len}")) {
                    return Err(format!("expected 416, got {answer:?}"));
                }
                if answer.cache_control.is_some() || !answer.body.is_empty() {
                    return Err(format!("an error must not be cached: {answer:?}"));
                }
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:assets.range-requests/test]
    #[tokio::test]
    async fn conditions_decide_before_the_range() -> Result<(), String> {
        struct Report {
            content_len: usize,
            valid_if_range: Vec<Served>,
            outdated_if_range: Vec<Served>,
            unchanged: Vec<Served>,
            head: Vec<Served>,
            compressed: Vec<Served>,
        }

        async fn produce() -> Report {
            let content = numbered_lines();
            let hash = content_hash(&content);
            let (etag, of_the_sibling) = (format!("\"{hash}\""), format!("\"{hash}-br\""));
            let range = (header::RANGE, "bytes=5-9");
            let answers = serve(
                "range-conditions",
                &content,
                &[
                    (Method::GET, &[range.clone(), (header::IF_RANGE, &etag)]),
                    (
                        Method::GET,
                        &[range.clone(), (header::IF_RANGE, &of_the_sibling)],
                    ),
                    (
                        Method::GET,
                        &[range.clone(), (header::IF_NONE_MATCH, &etag)],
                    ),
                    (Method::HEAD, &[range]),
                    (Method::GET, &[(header::ACCEPT_ENCODING, "br")]),
                    (Method::GET, &[(header::ACCEPT_ENCODING, "gzip")]),
                ],
            )
            .await;
            let nth = |n: usize| vec![answers[n].clone(), answers[n + 6].clone()];
            Report {
                content_len: content.len(),
                valid_if_range: nth(0),
                outdated_if_range: nth(1),
                unchanged: nth(2),
                head: nth(3),
                compressed: [nth(4), nth(5)].concat(),
            }
        }

        fn assert_report(
            Report {
                content_len,
                valid_if_range,
                outdated_if_range,
                unchanged,
                head,
                compressed,
            }: Report,
        ) -> Result<(), String> {
            for (condition, answers, status, body_len) in [
                ("a valid If-Range", valid_if_range, 206, 5),
                ("an outdated If-Range", outdated_if_range, 200, content_len),
                ("a matching If-None-Match", unchanged, 304, 0),
                ("HEAD", head, 200, 0),
            ] {
                let got: Vec<_> = answers.iter().map(|a| (a.status, a.body.len())).collect();
                if got != [(status, body_len); 2] {
                    return Err(format!("{condition} gives {status}, not {got:?}"));
                }
            }
            for answer in compressed {
                if answer.encoding.is_none() || answer.accept_ranges.is_some() {
                    let Served {
                        status,
                        encoding,
                        accept_ranges,
                        ..
                    } = answer;
                    return Err(format!("{status} {encoding:?} offers {accept_ranges:?}"));
                }
            }
            Ok(())
        }

        assert_report(produce().await)
    }
}
