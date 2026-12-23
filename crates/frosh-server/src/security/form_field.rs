use futures_util::{StreamExt, stream};
use poem::{Body, Request};

/// How far into a body a field is looked for. The rest is left on the wire, so
/// an upload is neither held in memory nor waited for.
const SEARCH_LIMIT: usize = 1024 * 1024;

enum FormEncoding {
    Urlencoded,
    Multipart { boundary: String },
}

impl FormEncoding {
    fn of(req: &Request) -> Option<Self> {
        let content_type = req.content_type()?;
        let essence = content_type.split(';').next().unwrap_or_default().trim();
        if essence.eq_ignore_ascii_case("application/x-www-form-urlencoded") {
            return Some(Self::Urlencoded);
        }
        let boundary = multer::parse_boundary(content_type).ok()?;
        Some(Self::Multipart { boundary })
    }
}

/// One field of a submitted form. The body stays whole for the handler.
pub(crate) async fn form_field(req: &mut Request, name: &str) -> Option<String> {
    let encoding = FormEncoding::of(req)?;
    let head = read_ahead(req).await.ok()?;
    match encoding {
        FormEncoding::Urlencoded => form_urlencoded::parse(&head)
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.into_owned()),
        FormEncoding::Multipart { boundary } => {
            let source = stream::once(std::future::ready(Ok::<_, std::io::Error>(head)));
            let mut form = multer::Multipart::new(source, boundary);
            while let Some(field) = form.next_field().await.ok()? {
                if field.name() == Some(name) {
                    return field.text().await.ok();
                }
            }
            None
        }
    }
}

async fn read_ahead(req: &mut Request) -> std::io::Result<Vec<u8>> {
    let mut rest = req.take_body().into_bytes_stream();
    let mut head = Vec::new();
    while head.len() < SEARCH_LIMIT
        && let Some(chunk) = rest.next().await
    {
        head.extend_from_slice(&chunk?);
    }
    let replayed = stream::once(std::future::ready(Ok(head.clone().into())));
    req.set_body(Body::from_bytes_stream(replayed.chain(rest)));
    head.truncate(SEARCH_LIMIT);
    Ok(head)
}
