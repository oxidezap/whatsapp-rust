use super::*;

#[test]
fn unsupported_methods_are_rejected_before_scheduling_blocking_work() {
    let client = UreqHttpClient::new();
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    for method in ["PUT", "get", ""] {
        let mut request = HttpRequest::get("https://cdn.invalid/a");
        request.method = method.into();
        let mut execution = std::pin::pin!(client.execute_typed(request));
        let std::task::Poll::Ready(Err(HttpError::Adapter(error))) =
            execution.as_mut().poll(&mut context)
        else {
            panic!("unsupported method must fail immediately");
        };
        assert!(
            matches!(error.downcast_ref::<UreqHttpError>(), Some(UreqHttpError::UnsupportedMethod(value)) if value == method)
        );
    }
}

/// A request that never reaches the wire must not move the report: an
/// unsupported method is rejected before any connection is attempted.
#[tokio::test(flavor = "current_thread")]
async fn a_rejected_request_leaves_the_pool_reported_empty() {
    let client = UreqHttpClient::new();
    client
        .execute({
            let mut request = HttpRequest::get("http://127.0.0.1:0/never");
            request.method = "PATCH".into();
            request
        })
        .await
        .expect_err("PATCH is not supported");
    client
        .execute_upload(
            HttpRequest::get("http://127.0.0.1:0/never"),
            Box::new(std::io::Cursor::new(vec![1u8])),
            1,
        )
        .expect_err("upload streaming is POST-only");

    assert_eq!(
        client.resource_report().and_then(|r| r.pool_buffer_bytes),
        Some(0),
        "nothing connected, so nothing is pooled"
    );
}
