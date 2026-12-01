use crate::usage::UsageWindow;

mod anthropic;
mod ollama_cloud;
mod openai;
mod opencode;

/// Common provider interface, to be used by the runtime
// Temporary: unused until the backend implementations land; removed then.
#[allow(dead_code)]
pub trait Provider: Sized {
    type Error: std::error::Error;
    type InitArgs;
    /// Starts provider-specific stuff
    fn init(params: Self::InitArgs) -> impl Future<Output = Result<Self, Self::Error>>;
    /// Runs the limit query
    fn query_limits(&mut self) -> impl Future<Output = Result<Box<[UsageWindow]>, Self::Error>>;
    /// Called before the provider is dropped, to allow time to gracefully exit,
    /// deauth, etc.
    fn close(&mut self) -> Box<dyn Future<Output = Result<(), Self::Error>>>;
}
