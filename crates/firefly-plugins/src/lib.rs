//! Firefly embedded QuickJS plugin runtime, host capabilities, and plugin distribution.

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg(test)]
mod tests {
    use super::*;
    use rquickjs::{AsyncContext, AsyncRuntime};

    #[tokio::test]
    async fn rquickjs_async_runtime_smoke_test() {
        assert_eq!(VERSION, firefly_core::VERSION);
        let runtime = AsyncRuntime::new().expect("create QuickJS AsyncRuntime");
        let context = AsyncContext::full(&runtime)
            .await
            .expect("create QuickJS AsyncContext");
        let sum: i32 = context
            .with(|ctx| ctx.eval::<i32, _>("1 + 1"))
            .await
            .expect("evaluate JS expression");
        assert_eq!(sum, 2);
    }
}
