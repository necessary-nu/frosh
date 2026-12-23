use frosh::prelude::*;

pub fn middleware<S>() -> [SharedMiddleware<S>; 1]
where
    S: Clone + Send + Sync + 'static,
{
    [crate::shared::guard()]
}
