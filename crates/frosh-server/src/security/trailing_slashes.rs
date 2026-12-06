use poem::Response;
use poem::http::{StatusCode, header};

use crate::context::{BoxFuture, Context, Middleware, RouteResult};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrailingSlash {
    Always,
    Never,
}

pub struct TrailingSlashesMiddleware {
    mode: TrailingSlash,
    status: StatusCode,
}

impl TrailingSlashesMiddleware {
    pub fn with_status(mut self, status: StatusCode) -> Self {
        self.status = status;
        self
    }
}

// [spec:frosh:req:security.trailing-slashes]
impl<S: Clone + Send + Sync + 'static> Middleware<S> for TrailingSlashesMiddleware {
    fn call(&self, ctx: Context<S>) -> BoxFuture<'static, RouteResult> {
        let mode = self.mode;
        let status = self.status;
        Box::pin(async move {
            let uri = ctx.url();
            let path = uri.path();
            if path != "/" {
                let target_path = match mode {
                    TrailingSlash::Always if !path.ends_with('/') => Some(format!("{path}/")),
                    TrailingSlash::Never if path.ends_with('/') => {
                        let trimmed = path.trim_end_matches('/');
                        Some(if trimmed.is_empty() {
                            "/".to_owned()
                        } else {
                            trimmed.to_owned()
                        })
                    }
                    _ => None,
                };

                if let Some(new_path) = target_path {
                    let location = match uri.query() {
                        Some(q) => format!("{new_path}?{q}"),
                        None => new_path,
                    };
                    return Ok(Response::builder()
                        .status(status)
                        .header(header::LOCATION, location)
                        .finish());
                }
            }
            ctx.next().await
        })
    }
}

pub fn trailing_slashes(mode: TrailingSlash) -> TrailingSlashesMiddleware {
    TrailingSlashesMiddleware {
        mode,
        status: StatusCode::PERMANENT_REDIRECT,
    }
}
