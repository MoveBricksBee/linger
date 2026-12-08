//! Actionable transport errors shared by native send and metadata readers.

pub(crate) fn workspace_routing_hint(message: &str) -> Option<&'static str> {
    message.trim().eq_ignore_ascii_case("workspace routing discovery timed out").then_some(
        "ChatGPT 账号工作区连接超时，请检查网络或切换可用的代理节点后重试。（workspace routing discovery timed out）"
    )
}

/// Routing discovery runs at app-server startup. A failed discovery is retried
/// by the server on the next account/read, on the same connection. Retry only
/// that read, once; never replay a turn, an unknown delivery or a login failure.
pub(crate) fn read_account<T>(mut request: impl FnMut() -> Result<T, String>) -> Result<T, String> {
    let first = request();
    match first {
        Err(error) if workspace_routing_hint(&error).is_some()
            || error.trim() == workspace_routing_hint("workspace routing discovery timed out").unwrap() => request(),
        result => result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routing_timeout_explains_the_network_failure_without_claiming_delivery() {
        let hint = workspace_routing_hint("workspace routing discovery timed out").unwrap();
        assert!(hint.contains("账号工作区连接超时"));
        assert!(hint.contains("代理节点"));
        assert!(hint.contains("workspace routing discovery timed out"));
        assert!(!hint.contains("未发送"));
        assert_eq!(workspace_routing_hint("  workspace routing discovery timed out\n"), Some(hint));
    }

    #[test]
    fn routing_hint_never_reclassifies_unknown_delivery_or_writer_conflicts() {
        for message in [
            "[delivery_unknown] workspace routing discovery timed out",
            "thread exact-thread already has an active writer",
            "Shared owner snapshot timed out",
            "invalid api key",
        ] {
            assert_eq!(workspace_routing_hint(message), None, "{message}");
        }
    }

    #[test]
    fn account_read_recovers_on_the_same_connection_after_one_routing_timeout() {
        for error in ["workspace routing discovery timed out",
            workspace_routing_hint("workspace routing discovery timed out").unwrap()] {
            let mut calls = 0;
            let value = read_account(|| {
                calls += 1;
                if calls == 1 { Err(error.into()) } else { Ok("verified account") }
            });
            assert_eq!(value.unwrap(), "verified account");
            assert_eq!(calls, 2);
        }
    }

    #[test]
    fn account_read_retry_is_bounded_and_returns_the_last_error() {
        for second in ["workspace routing discovery timed out", "unauthorized", "cancelled"] {
            let mut calls = 0;
            let value: Result<(), String> = read_account(|| {
                calls += 1;
                Err(if calls == 1 { "workspace routing discovery timed out" } else { second }.into())
            });
            assert_eq!(value.unwrap_err(), second);
            assert_eq!(calls, 2);
        }
    }

    #[test]
    fn account_read_never_retries_success_auth_errors_transport_loss_or_unknown_delivery() {
        let mut calls = 0;
        assert_eq!(read_account(|| { calls += 1; Ok::<_, String>(42) }).unwrap(), 42);
        assert_eq!(calls, 1);
        for error in ["unauthorized", "invalid api key", "thread exact-thread already has an active writer",
            "[delivery_unknown] workspace routing discovery timed out", "静默引擎响应超时", "connection closed"] {
            let mut calls = 0;
            let result: Result<(), String> = read_account(|| { calls += 1; Err(error.into()) });
            assert_eq!(result.unwrap_err(), error);
            assert_eq!(calls, 1);
        }
    }
}
