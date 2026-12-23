//! Only HTTP data crosses the worker boundary. JS objects stay on the VM thread.
use boa_engine::{Context, Finalize, JsData, JsError, JsObject, JsResult, JsString, Trace};
use boa_runtime::{
    abort::JsAbortSignal,
    fetch::{Fetcher, request::JsRequest, response::JsResponse},
};
use std::{cell::RefCell, rc::Rc, time::Duration};

#[derive(Debug, Trace, Finalize, JsData)]
pub(super) struct Http {
    #[unsafe_ignore_trace]
    pub(super) runtime: tokio::runtime::Runtime,
    #[unsafe_ignore_trace]
    client: reqwest::Client,
}

impl Http {
    pub(super) fn new() -> JsResult<Self> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(JsError::from_rust)?;
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(JsError::from_rust)?;
        Ok(Self { runtime, client })
    }
}

impl Fetcher for Http {
    async fn fetch(
        self: Rc<Self>,
        request: JsRequest,
        signal: Option<JsObject>,
        context: &RefCell<&mut Context>,
    ) -> JsResult<JsResponse> {
        let (parts, body) = request.into_inner().into_parts();
        let mut req = self
            .client
            .request(parts.method, parts.uri.to_string())
            .headers(parts.headers);
        if let Some(bytes) = body {
            req = req.body(bytes);
        }
        let transfer = async move {
            let response = req.send().await?;
            let url = response.url().to_string();
            let mut result = http::Response::new(Vec::new());
            *result.status_mut() = response.status();
            *result.headers_mut() = response.headers().clone();
            *result.body_mut() = response.bytes().await?.to_vec();
            Ok::<_, reqwest::Error>((url, result))
        };
        // A JS abort does not wake a pending socket. Check the thread-safe token
        // on the I/O worker, so even a silent server cannot delay shutdown.
        let token = signal
            .as_ref()
            .and_then(|s| s.downcast_ref::<JsAbortSignal>())
            .map(|s| s.cancellation_token());
        let output = self
            .runtime
            .spawn(async move {
                let Some(token) = token else {
                    return Some(transfer.await);
                };
                let mut transfer = std::pin::pin!(transfer);
                while !token.is_cancelled() {
                    if let Ok(response) =
                        tokio::time::timeout(Duration::from_millis(16), &mut transfer).await
                    {
                        return Some(response);
                    }
                }
                None
            })
            .await
            .map_err(JsError::from_rust)?;
        if let Some(signal) = signal
            .as_ref()
            .and_then(|s| s.downcast_ref::<JsAbortSignal>())
            && signal.is_aborted()
        {
            return Err(JsError::from_opaque(
                signal.abort_reason(&mut context.borrow_mut()),
            ));
        }
        let (url, response) = output
            .ok_or_else(|| boa_engine::js_error!(Error: "request cancelled"))?
            .map_err(JsError::from_rust)?;
        Ok(JsResponse::basic(JsString::from(url), response))
    }
}
