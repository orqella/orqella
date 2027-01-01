//! Production Desktop handler for the distinct native remembered-module
//! endpoint. The handler owns no runtime of its own: every non-availability
//! operation resolves the accepted lazy `AppState` runtime and maps typed
//! non-secret DTOs across the gateway boundary.
use super::*;
use crate::approval_coordinator::{ConnectionKind, LocalConnectionProbe};
use crate::scoped_approvals::{ApprovalPersistence, CredentialVault};
use crate::scoped_host::bridge::BackendFuture;
use crate::scoped_host::runtime::{
    NativeWindowHost, RememberedConfirm, RememberedConfirmPhase, RememberedForgetPhase,
    RememberedForgetState, RememberedModulePhase as RuntimePhase,
    RememberedModuleSummary as RuntimeSummary, RememberedOpenOutcome, RememberedOpenRequest,
    RememberedOpenState, RememberedReconcile, RememberedReconcilePhase, RememberedReview,
    RuntimeCommandGuard, ScopedHostRuntime,
};
use orqella_desktop_gateway::{
    RememberedModuleAvailability, RememberedModuleAvailabilityReason, RememberedModuleCancel,
    RememberedModuleCommand, RememberedModuleConfirm, RememberedModuleConfirmPhase,
    RememberedModuleError, RememberedModuleErrorCode, RememberedModuleForgetPhase,
    RememberedModuleForgetState, RememberedModuleGuard, RememberedModuleHandler,
    RememberedModuleOpen, RememberedModuleOpenState, RememberedModuleReconcile,
    RememberedModuleReconcilePhase, RememberedModuleRequest, RememberedModuleResponse,
    RememberedModuleReview, RememberedModuleSummary, RememberedModuleSummaryPhase,
};
use std::future::Future;
use std::pin::Pin;
use uuid::Uuid;

#[derive(Clone)]
struct GatewayGuard {
    session: u64,
    profile_generation: u64,
    gateway_origin: String,
    expected_machine: String,
}

impl GatewayGuard {
    fn check(&self, state: &AppState) -> Result<(), RememberedModuleError> {
        ensure_session_current(state, self.session)
            .map_err(|_| RememberedModuleError::connection_changed())?;
        if state.scoped_connection.snapshot().profile_generation != self.profile_generation {
            return Err(RememberedModuleError::connection_changed());
        }
        let origin = state
            .gateway_origin
            .lock()
            .expect("gateway origin lock")
            .clone();
        if origin.as_deref() != Some(self.gateway_origin.as_str()) {
            return Err(RememberedModuleError::connection_changed());
        }
        Ok(())
    }
}

#[derive(Clone)]
struct HandlerGuard {
    local: GatewayGuard,
    state: Arc<AppState>,
    home: RememberedModuleGuard,
}

impl HandlerGuard {
    async fn check(&self) -> Result<(), RememberedModuleError> {
        self.local.check(&self.state)?;
        (self.home)().await?;
        Ok(())
    }

    fn runtime_guard(&self) -> RuntimeCommandGuard {
        let guard = self.clone();
        Arc::new(move || {
            let guard = guard.clone();
            Box::pin(async move { guard.check().await.is_ok() })
        })
    }
}

trait RememberedRuntimeApi: Send + Sync + 'static {
    fn list<'a>(&'a self)
    -> BackendFuture<'a, Result<Vec<RuntimeSummary>, ScopedHostRuntimeError>>;
    fn status<'a>(
        &'a self,
        action: Uuid,
    ) -> BackendFuture<'a, Result<RuntimeSummary, ScopedHostRuntimeError>>;
    fn review_guarded<'a>(
        &'a self,
        module: String,
        label: Option<String>,
        guard: RuntimeCommandGuard,
    ) -> BackendFuture<'a, Result<RememberedReview, ScopedHostRuntimeError>>;
    fn confirm_guarded<'a>(
        &'a self,
        action: Uuid,
        guard: RuntimeCommandGuard,
    ) -> BackendFuture<'a, Result<RememberedConfirm, ScopedHostRuntimeError>>;
    fn reconcile_guarded<'a>(
        &'a self,
        action: Uuid,
        guard: RuntimeCommandGuard,
    ) -> BackendFuture<'a, Result<RememberedReconcile, ScopedHostRuntimeError>>;
    fn cancel_guarded<'a>(
        &'a self,
        action: Uuid,
        guard: RuntimeCommandGuard,
    ) -> BackendFuture<'a, Result<(), ScopedHostRuntimeError>>;
    fn discard_pending_review(&self, action: Uuid) -> bool;
    fn open_guarded<'a>(
        &'a self,
        request: RememberedOpenRequest,
        guard: RuntimeCommandGuard,
    ) -> BackendFuture<'a, Result<RememberedOpenOutcome, ScopedHostRuntimeError>>;
    fn forget_guarded<'a>(
        &'a self,
        action: Uuid,
        guard: RuntimeCommandGuard,
    ) -> BackendFuture<'a, Result<RememberedForgetState, ScopedHostRuntimeError>>;
    fn retry_forget_guarded<'a>(
        &'a self,
        action: Uuid,
        guard: RuntimeCommandGuard,
    ) -> BackendFuture<'a, Result<RememberedForgetState, ScopedHostRuntimeError>>;
}

impl<P, V, C, H> RememberedRuntimeApi for ScopedHostRuntime<P, V, C, H>
where
    P: ApprovalPersistence + Send + Sync + 'static,
    V: CredentialVault + Send + Sync + 'static,
    C: LocalConnectionProbe + 'static,
    H: NativeWindowHost,
{
    fn list<'a>(
        &'a self,
    ) -> BackendFuture<'a, Result<Vec<RuntimeSummary>, ScopedHostRuntimeError>> {
        Box::pin(async move { ScopedHostRuntime::list(self).await })
    }

    fn status<'a>(
        &'a self,
        action: Uuid,
    ) -> BackendFuture<'a, Result<RuntimeSummary, ScopedHostRuntimeError>> {
        Box::pin(async move { ScopedHostRuntime::status(self, action).await })
    }

    fn review_guarded<'a>(
        &'a self,
        module: String,
        label: Option<String>,
        guard: RuntimeCommandGuard,
    ) -> BackendFuture<'a, Result<RememberedReview, ScopedHostRuntimeError>> {
        Box::pin(async move {
            ScopedHostRuntime::review_guarded(self, module, label, Some(&guard)).await
        })
    }

    fn confirm_guarded<'a>(
        &'a self,
        action: Uuid,
        guard: RuntimeCommandGuard,
    ) -> BackendFuture<'a, Result<RememberedConfirm, ScopedHostRuntimeError>> {
        Box::pin(
            async move { ScopedHostRuntime::confirm_guarded(self, action, Some(&guard)).await },
        )
    }

    fn reconcile_guarded<'a>(
        &'a self,
        action: Uuid,
        guard: RuntimeCommandGuard,
    ) -> BackendFuture<'a, Result<RememberedReconcile, ScopedHostRuntimeError>> {
        Box::pin(
            async move { ScopedHostRuntime::reconcile_guarded(self, action, Some(&guard)).await },
        )
    }

    fn cancel_guarded<'a>(
        &'a self,
        action: Uuid,
        guard: RuntimeCommandGuard,
    ) -> BackendFuture<'a, Result<(), ScopedHostRuntimeError>> {
        Box::pin(async move { ScopedHostRuntime::cancel_guarded(self, action, Some(&guard)).await })
    }

    fn discard_pending_review(&self, action: Uuid) -> bool {
        ScopedHostRuntime::discard_pending_review(self, action)
    }

    fn open_guarded<'a>(
        &'a self,
        request: RememberedOpenRequest,
        guard: RuntimeCommandGuard,
    ) -> BackendFuture<'a, Result<RememberedOpenOutcome, ScopedHostRuntimeError>> {
        Box::pin(async move { ScopedHostRuntime::open_guarded(self, request, guard).await })
    }

    fn forget_guarded<'a>(
        &'a self,
        action: Uuid,
        guard: RuntimeCommandGuard,
    ) -> BackendFuture<'a, Result<RememberedForgetState, ScopedHostRuntimeError>> {
        Box::pin(async move { ScopedHostRuntime::forget_guarded(self, action, Some(&guard)).await })
    }

    fn retry_forget_guarded<'a>(
        &'a self,
        action: Uuid,
        guard: RuntimeCommandGuard,
    ) -> BackendFuture<'a, Result<RememberedForgetState, ScopedHostRuntimeError>> {
        Box::pin(async move {
            ScopedHostRuntime::retry_forget_guarded(self, action, Some(&guard)).await
        })
    }
}

type RuntimeFuture = Pin<
    Box<
        dyn Future<Output = Result<Arc<dyn RememberedRuntimeApi>, ScopedHostRuntimeError>>
            + Send
            + 'static,
    >,
>;
type RuntimeProvider = Arc<dyn Fn() -> RuntimeFuture + Send + Sync + 'static>;

pub(super) fn handler(
    app: &tauri::AppHandle,
    state: &Arc<AppState>,
    gateway_origin: &str,
    expected_machine: &str,
) -> RememberedModuleHandler {
    let provider_app = app.clone();
    let provider: RuntimeProvider = Arc::new(move || {
        let app = provider_app.clone();
        Box::pin(async move {
            let state = app.state::<Arc<AppState>>();
            let runtime = ensure_scoped_host(&app, &state).await?;
            Ok(runtime as Arc<dyn RememberedRuntimeApi>)
        })
    });
    handler_with_provider(app, state, gateway_origin, expected_machine, provider)
}

fn handler_with_provider<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    state: &Arc<AppState>,
    gateway_origin: &str,
    expected_machine: &str,
    provider: RuntimeProvider,
) -> RememberedModuleHandler {
    let app = app.clone();
    let local = GatewayGuard {
        session: state.session.load(Ordering::SeqCst),
        profile_generation: state.scoped_connection.snapshot().profile_generation,
        gateway_origin: gateway_origin.trim_end_matches('/').to_owned(),
        expected_machine: expected_machine.to_owned(),
    };
    Arc::new(
        move |request: RememberedModuleRequest, home: RememberedModuleGuard| {
            let app = app.clone();
            let local = local.clone();
            let provider = provider.clone();
            Box::pin(async move {
                let state = app.state::<Arc<AppState>>().inner().clone();
                let guard = HandlerGuard {
                    local,
                    state: state.clone(),
                    home,
                };
                guard.check().await?;
                if request.home.machine != guard.local.expected_machine {
                    return Err(RememberedModuleError::connection_changed());
                }
                let command = request.command;
                let result = execute(&state, &guard, provider, command).await;
                guard.check().await?;
                result
            })
        },
    )
}

async fn execute(
    state: &Arc<AppState>,
    guard: &HandlerGuard,
    provider: RuntimeProvider,
    command: RememberedModuleCommand,
) -> Result<RememberedModuleResponse, RememberedModuleError> {
    if matches!(command, RememberedModuleCommand::Availability) {
        return availability(state, &guard.local);
    }
    let runtime = provider().await.map_err(map_runtime_error)?;
    if let Err(error) = guard.check().await {
        match command {
            RememberedModuleCommand::Confirm { action }
            | RememberedModuleCommand::Cancel { action } => {
                let _ = runtime.discard_pending_review(action);
            }
            _ => {}
        }
        return Err(error);
    }
    let runtime_guard = guard.runtime_guard();
    match command {
        RememberedModuleCommand::Availability => unreachable!(),
        RememberedModuleCommand::List => {
            runtime
                .list()
                .await
                .map_err(map_runtime_error)
                .map(|items| {
                    RememberedModuleResponse::List(items.into_iter().map(summary_dto).collect())
                })
        }
        RememberedModuleCommand::Status { action } => runtime
            .status(action)
            .await
            .map_err(map_runtime_error)
            .map(|summary| RememberedModuleResponse::Status(summary_dto(summary))),
        RememberedModuleCommand::Review { module, label } => runtime
            .review_guarded(module, label, runtime_guard)
            .await
            .map_err(map_runtime_error)
            .map(|review| {
                RememberedModuleResponse::Review(RememberedModuleReview {
                    action: review.action,
                    module: review.module,
                    resource_name: review.resource_name,
                    permissions: review.permissions,
                    expires_in_secs: review.expires_in_secs,
                })
            }),
        RememberedModuleCommand::Confirm { action } => runtime
            .confirm_guarded(action, runtime_guard)
            .await
            .map_err(map_runtime_error)
            .map(|confirmed| {
                RememberedModuleResponse::Confirm(RememberedModuleConfirm {
                    action: confirmed.action,
                    phase: match confirmed.phase {
                        RememberedConfirmPhase::Remembered => {
                            RememberedModuleConfirmPhase::Remembered
                        }
                        RememberedConfirmPhase::PendingForget => {
                            RememberedModuleConfirmPhase::PendingForget
                        }
                        RememberedConfirmPhase::Uncertain => {
                            RememberedModuleConfirmPhase::Uncertain
                        }
                    },
                })
            }),
        RememberedModuleCommand::Reconcile { action } => runtime
            .reconcile_guarded(action, runtime_guard)
            .await
            .map_err(map_runtime_error)
            .map(|reconciled| {
                RememberedModuleResponse::Reconcile(RememberedModuleReconcile {
                    action: reconciled.action,
                    phase: match reconciled.phase {
                        RememberedReconcilePhase::Remembered => {
                            RememberedModuleReconcilePhase::Remembered
                        }
                        RememberedReconcilePhase::NotRemembered => {
                            RememberedModuleReconcilePhase::NotRemembered
                        }
                        RememberedReconcilePhase::Revoked => {
                            RememberedModuleReconcilePhase::Revoked
                        }
                        RememberedReconcilePhase::Pending => {
                            RememberedModuleReconcilePhase::Pending
                        }
                    },
                })
            }),
        RememberedModuleCommand::Cancel { action } => {
            runtime
                .cancel_guarded(action, runtime_guard)
                .await
                .map_err(map_runtime_error)?;
            Ok(RememberedModuleResponse::Cancel(RememberedModuleCancel {
                action,
                canceled: true,
            }))
        }
        RememberedModuleCommand::Open {
            action,
            module,
            duplicate,
        } => match runtime
            .open_guarded(
                RememberedOpenRequest {
                    action,
                    module,
                    duplicate,
                },
                runtime_guard,
            )
            .await
        {
            Ok(opened) => Ok(RememberedModuleResponse::Open(RememberedModuleOpen {
                state: match opened.state {
                    RememberedOpenState::Focused => RememberedModuleOpenState::Focused,
                    RememberedOpenState::Opened => RememberedModuleOpenState::Opened,
                },
                action: Some(opened.action),
            })),
            Err(ScopedHostRuntimeError::NotRemembered | ScopedHostRuntimeError::NotFound) => {
                Ok(RememberedModuleResponse::Open(RememberedModuleOpen {
                    state: RememberedModuleOpenState::NotRemembered,
                    action: None,
                }))
            }
            Err(ScopedHostRuntimeError::Ambiguous) => {
                Ok(RememberedModuleResponse::Open(RememberedModuleOpen {
                    state: RememberedModuleOpenState::Ambiguous,
                    action: None,
                }))
            }
            Err(error) => Err(map_runtime_error(error)),
        },
        RememberedModuleCommand::Forget { action } => runtime
            .forget_guarded(action, runtime_guard)
            .await
            .map_err(map_runtime_error)
            .map(|forget| RememberedModuleResponse::Forget(forget_dto(forget))),
        RememberedModuleCommand::RetryForget { action } => runtime
            .retry_forget_guarded(action, runtime_guard)
            .await
            .map_err(map_runtime_error)
            .map(|forget| RememberedModuleResponse::RetryForget(forget_dto(forget))),
    }
}

fn availability(
    state: &AppState,
    guard: &GatewayGuard,
) -> Result<RememberedModuleResponse, RememberedModuleError> {
    let snapshot = state.scoped_connection.snapshot();
    let (available, reason) = match snapshot.kind {
        ConnectionKind::Local => {
            if cfg!(target_os = "linux")
                && snapshot.machine.as_deref() == Some(guard.expected_machine.as_str())
            {
                (true, RememberedModuleAvailabilityReason::Ready)
            } else {
                (false, RememberedModuleAvailabilityReason::Unavailable)
            }
        }
        ConnectionKind::UnsupportedRemote => (false, RememberedModuleAvailabilityReason::Remote),
        ConnectionKind::Disconnected => (false, RememberedModuleAvailabilityReason::Unavailable),
    };
    Ok(RememberedModuleResponse::Availability(
        RememberedModuleAvailability { available, reason },
    ))
}

fn summary_dto(summary: RuntimeSummary) -> RememberedModuleSummary {
    RememberedModuleSummary {
        action: summary.action,
        module: summary.module,
        label: summary.label,
        phase: match summary.phase {
            RuntimePhase::Preparing => RememberedModuleSummaryPhase::Preparing,
            RuntimePhase::Unconfirmed => RememberedModuleSummaryPhase::Unconfirmed,
            RuntimePhase::Uncertain => RememberedModuleSummaryPhase::Uncertain,
            RuntimePhase::Remembered => RememberedModuleSummaryPhase::Remembered,
            RuntimePhase::PendingForget => RememberedModuleSummaryPhase::PendingForget,
            RuntimePhase::PendingForgetCommit => RememberedModuleSummaryPhase::PendingForgetCommit,
            RuntimePhase::PendingForgetRevoke => RememberedModuleSummaryPhase::PendingForgetRevoke,
            RuntimePhase::LocalOnly => RememberedModuleSummaryPhase::LocalOnly,
            RuntimePhase::Forgotten => RememberedModuleSummaryPhase::Forgotten,
        },
        local_purge_complete: summary.local_purge_complete,
        hub_revoke_complete: summary.hub_revoke_complete,
    }
}

fn forget_dto(forget: RememberedForgetState) -> RememberedModuleForgetState {
    RememberedModuleForgetState {
        action: forget.action,
        phase: match forget.phase {
            RememberedForgetPhase::Pending => RememberedModuleForgetPhase::Pending,
            RememberedForgetPhase::Forgotten => RememberedModuleForgetPhase::Forgotten,
            RememberedForgetPhase::LocalOnly => RememberedModuleForgetPhase::LocalOnly,
        },
        local_purge_complete: forget.local_purge_complete,
        hub_revoke_complete: forget.hub_revoke_complete,
    }
}

fn map_runtime_error(error: ScopedHostRuntimeError) -> RememberedModuleError {
    let code = match error {
        ScopedHostRuntimeError::UnsupportedRemote => RememberedModuleErrorCode::Unsupported,
        ScopedHostRuntimeError::Unavailable => RememberedModuleErrorCode::Unavailable,
        ScopedHostRuntimeError::InvalidInput => RememberedModuleErrorCode::InvalidInput,
        ScopedHostRuntimeError::InvalidState => RememberedModuleErrorCode::InvalidState,
        ScopedHostRuntimeError::NotRemembered => RememberedModuleErrorCode::NotRemembered,
        ScopedHostRuntimeError::Ambiguous => RememberedModuleErrorCode::Ambiguous,
        ScopedHostRuntimeError::VaultUnavailable => RememberedModuleErrorCode::KeychainUnavailable,
        ScopedHostRuntimeError::CleanupPending => RememberedModuleErrorCode::CleanupPending,
        ScopedHostRuntimeError::PendingForget { .. } => RememberedModuleErrorCode::ForgetPending,
        ScopedHostRuntimeError::StorageUnavailable => RememberedModuleErrorCode::StorageUnavailable,
        ScopedHostRuntimeError::StorageCorrupt => RememberedModuleErrorCode::StorageCorrupt,
        ScopedHostRuntimeError::ReviewExpired => RememberedModuleErrorCode::ReviewExpired,
        ScopedHostRuntimeError::ReviewChanged => RememberedModuleErrorCode::ReviewChanged,
        ScopedHostRuntimeError::UncertainCommit => RememberedModuleErrorCode::UncertainCommit,
        ScopedHostRuntimeError::NotPendingReview => RememberedModuleErrorCode::NotPendingReview,
        ScopedHostRuntimeError::ConnectionChanged => RememberedModuleErrorCode::ConnectionChanged,
        ScopedHostRuntimeError::IdentityMismatch => RememberedModuleErrorCode::IdentityMismatch,
        ScopedHostRuntimeError::Denied => RememberedModuleErrorCode::Denied,
        ScopedHostRuntimeError::NotFound => RememberedModuleErrorCode::NotFound,
        ScopedHostRuntimeError::HiddenPurgeUnavailable => {
            RememberedModuleErrorCode::HiddenPurgeUnavailable
        }
        ScopedHostRuntimeError::WindowHostUnavailable => {
            RememberedModuleErrorCode::WindowUnavailable
        }
        ScopedHostRuntimeError::ProfilePortUnavailable => {
            RememberedModuleErrorCode::ProfileUnavailable
        }
        ScopedHostRuntimeError::ListenerUnavailable => {
            RememberedModuleErrorCode::ListenerUnavailable
        }
    };
    RememberedModuleError::new(code, error.message())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ready_state(machine: &str) -> AppState {
        let state = AppState::new();
        state.session.store(7, Ordering::SeqCst);
        *state.gateway_origin.lock().expect("gateway origin lock") =
            Some("http://127.0.0.1:19477".into());
        state.scoped_connection.publish_local(machine);
        state
    }

    fn guard_for(state: &AppState, machine: &str) -> GatewayGuard {
        GatewayGuard {
            session: 7,
            profile_generation: state.scoped_connection.snapshot().profile_generation,
            gateway_origin: "http://127.0.0.1:19477".into(),
            expected_machine: machine.into(),
        }
    }

    #[tokio::test]
    async fn availability_is_conditioned_on_supported_local_platform_and_explicit_states() {
        let state = ready_state("studio");
        let guard = guard_for(&state, "studio");
        assert_eq!(
            availability(&state, &guard).unwrap(),
            RememberedModuleResponse::Availability(RememberedModuleAvailability {
                available: cfg!(target_os = "linux"),
                reason: if cfg!(target_os = "linux") {
                    RememberedModuleAvailabilityReason::Ready
                } else {
                    RememberedModuleAvailabilityReason::Unavailable
                },
            })
        );

        assert!(
            !state.scoped_host.is_initialized().await,
            "availability must not initialize the lazy runtime"
        );
        let remote = state
            .scoped_connection
            .publish_unavailable(ConnectionKind::UnsupportedRemote, Some("other".into()));
        assert_eq!(
            availability(&state, &guard).unwrap(),
            RememberedModuleResponse::Availability(RememberedModuleAvailability {
                available: false,
                reason: RememberedModuleAvailabilityReason::Remote,
            })
        );
        let _ = remote;
        state
            .scoped_connection
            .publish_unavailable(ConnectionKind::Disconnected, None);
        assert_eq!(
            availability(&state, &guard).unwrap(),
            RememberedModuleResponse::Availability(RememberedModuleAvailability {
                available: false,
                reason: RememberedModuleAvailabilityReason::Unavailable,
            })
        );
    }

    #[test]
    fn gateway_guard_rejects_session_profile_and_gateway_replacement() {
        let state = ready_state("studio");
        let guard = guard_for(&state, "studio");
        assert!(guard.check(&state).is_ok());
        state.session.store(8, Ordering::SeqCst);
        assert_eq!(
            guard.check(&state).unwrap_err().code,
            RememberedModuleErrorCode::ConnectionChanged
        );
        state.session.store(7, Ordering::SeqCst);
        assert!(guard.check(&state).is_ok());
        state.scoped_connection.bump_profile_generation();
        assert_eq!(
            guard.check(&state).unwrap_err().code,
            RememberedModuleErrorCode::ConnectionChanged
        );
        let refreshed = guard_for(&state, "studio");
        *state.gateway_origin.lock().expect("gateway origin lock") = None;
        assert_eq!(
            refreshed.check(&state).unwrap_err().code,
            RememberedModuleErrorCode::ConnectionChanged
        );
    }

    #[test]
    fn runtime_errors_map_truthfully_to_stable_contract_codes() {
        for (error, code) in [
            (
                ScopedHostRuntimeError::VaultUnavailable,
                RememberedModuleErrorCode::KeychainUnavailable,
            ),
            (
                ScopedHostRuntimeError::CleanupPending,
                RememberedModuleErrorCode::CleanupPending,
            ),
            (
                ScopedHostRuntimeError::PendingForget {
                    local_purge_complete: true,
                    hub_revoke_complete: false,
                },
                RememberedModuleErrorCode::ForgetPending,
            ),
            (
                ScopedHostRuntimeError::UnsupportedRemote,
                RememberedModuleErrorCode::Unsupported,
            ),
            (
                ScopedHostRuntimeError::ReviewExpired,
                RememberedModuleErrorCode::ReviewExpired,
            ),
            (
                ScopedHostRuntimeError::ReviewChanged,
                RememberedModuleErrorCode::ReviewChanged,
            ),
            (
                ScopedHostRuntimeError::UncertainCommit,
                RememberedModuleErrorCode::UncertainCommit,
            ),
            (
                ScopedHostRuntimeError::NotRemembered,
                RememberedModuleErrorCode::NotRemembered,
            ),
            (
                ScopedHostRuntimeError::Ambiguous,
                RememberedModuleErrorCode::Ambiguous,
            ),
            (
                ScopedHostRuntimeError::StorageCorrupt,
                RememberedModuleErrorCode::StorageCorrupt,
            ),
            (
                ScopedHostRuntimeError::WindowHostUnavailable,
                RememberedModuleErrorCode::WindowUnavailable,
            ),
        ] {
            let mapped = map_runtime_error(error);
            assert_eq!(mapped.code, code);
            assert!(!mapped.message.is_empty());
            assert!(!mapped.message.contains("http"));
        }
    }

    mod integration {
        use super::*;
        use crate::approval_coordinator::WindowIntentId;
        use crate::approval_coordinator::tests::HostLeaseAuthorityFixture;
        use crate::scoped_approvals::{ApprovalState, PurgeScope};
        use crate::scoped_host::lifecycle::{HiddenPurgeExecutor, LifecycleHooks};
        use crate::scoped_host::owner::ScopedHostOwner;
        use crate::scoped_host::profile_port::{
            ScopedHostPortGuard, WEBKIT_PROFILE_DIR_NAME, prepare_profile_port,
        };
        use crate::scoped_host::runtime::{
            NativeWindowHost, NativeWindowOpenRequest, ScopedHostRuntime,
        };
        use axum::Router;
        use axum::http::header::{COOKIE, ORIGIN, SET_COOKIE};
        use axum::http::{HeaderMap, StatusCode};
        use axum::response::IntoResponse;
        use axum::routing::get;
        use orqella_desktop_gateway::{Gateway, GatewayConfig, Upstream};
        use reqwest::header::SET_COOKIE as RESPONSE_SET_COOKIE;
        use std::any::Any;
        use std::sync::Mutex as StdMutex;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tauri::test::{mock_builder, mock_context, noop_assets};
        use tokio::net::TcpListener;
        use tokio::sync::Mutex as AsyncMutex;
        use tokio::sync::oneshot;
        use tokio::task::JoinHandle;

        type IsolatedRuntime = ScopedHostRuntime<
            crate::approval_coordinator::tests::FakePersistence,
            crate::approval_coordinator::tests::FakeVault,
            crate::approval_coordinator::tests::StaticProbe,
            TestWindowHost,
        >;

        #[derive(Default)]
        struct TestWindowHost {
            opened: AtomicUsize,
            presented: AtomicUsize,
            closed: AtomicUsize,
        }

        impl NativeWindowHost for TestWindowHost {
            fn open<'a>(
                &'a self,
                _request: NativeWindowOpenRequest,
            ) -> BackendFuture<'a, Result<(), String>> {
                self.opened.fetch_add(1, Ordering::SeqCst);
                Box::pin(async { Ok(()) })
            }

            fn present<'a>(
                &'a self,
                _intent: WindowIntentId,
            ) -> BackendFuture<'a, Result<bool, String>> {
                self.presented.fetch_add(1, Ordering::SeqCst);
                Box::pin(async { Ok(true) })
            }

            fn close<'a>(
                &'a self,
                _intent: WindowIntentId,
            ) -> BackendFuture<'a, Result<(), String>> {
                self.closed.fetch_add(1, Ordering::SeqCst);
                Box::pin(async { Ok(()) })
            }

            fn close_scheduled(&self, _intent: WindowIntentId) {
                self.closed.fetch_add(1, Ordering::SeqCst);
            }

            fn close_all<'a>(&'a self) -> BackendFuture<'a, Result<(), String>> {
                self.closed.fetch_add(1, Ordering::SeqCst);
                Box::pin(async { Ok(()) })
            }
        }

        #[derive(Default)]
        struct TestHiddenPurge {
            calls: AtomicUsize,
        }

        impl HiddenPurgeExecutor for TestHiddenPurge {
            fn purge_scope<'a>(
                &'a self,
                scope: PurgeScope,
                _trusted_origin: &'a str,
                _webkit_dir: &'a Path,
            ) -> BackendFuture<'a, Result<PurgeScope, String>> {
                self.calls.fetch_add(1, Ordering::SeqCst);
                Box::pin(async move { Ok(scope) })
            }
        }

        struct RuntimeParts {
            owner: Arc<
                ScopedHostOwner<
                    crate::approval_coordinator::tests::FakePersistence,
                    crate::approval_coordinator::tests::FakeVault,
                    crate::approval_coordinator::tests::StaticProbe,
                >,
            >,
            guard: ScopedHostPortGuard,
            webkit_dir: PathBuf,
            connection: Arc<ScopedConnectionCell>,
            hidden: Arc<TestHiddenPurge>,
            host: Arc<TestWindowHost>,
        }

        type InitGate = (Option<oneshot::Sender<()>>, Option<oneshot::Receiver<()>>);

        struct RuntimeSeam {
            runtime: AsyncMutex<Option<Arc<IsolatedRuntime>>>,
            parts: StdMutex<Option<RuntimeParts>>,
            gate: StdMutex<Option<InitGate>>,
            calls: AtomicUsize,
            starts: AtomicUsize,
        }

        impl RuntimeSeam {
            fn provider(self: &Arc<Self>) -> RuntimeProvider {
                let seam = self.clone();
                Arc::new(move || {
                    let seam = seam.clone();
                    Box::pin(async move {
                        seam.calls.fetch_add(1, Ordering::SeqCst);
                        if let Some(runtime) = seam.runtime.lock().await.clone() {
                            return Ok(runtime as Arc<dyn RememberedRuntimeApi>);
                        }
                        let gate = seam.gate.lock().unwrap().take();
                        if let Some((entered, release)) = gate {
                            if let Some(entered) = entered {
                                let _ = entered.send(());
                            }
                            if let Some(release) = release {
                                let _ = release.await;
                            }
                        }
                        let parts = seam
                            .parts
                            .lock()
                            .unwrap()
                            .take()
                            .ok_or(ScopedHostRuntimeError::InvalidState)?;
                        seam.starts.fetch_add(1, Ordering::SeqCst);
                        let runtime = Arc::new(
                            ScopedHostRuntime::start(
                                parts.owner,
                                parts.guard,
                                parts.webkit_dir,
                                parts.connection,
                                LifecycleHooks::default(),
                                parts.hidden,
                                parts.host,
                            )
                            .await?,
                        );
                        *seam.runtime.lock().await = Some(runtime.clone());
                        Ok(runtime as Arc<dyn RememberedRuntimeApi>)
                    })
                })
            }

            fn hold_next_init(&self) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
                let (entered_tx, entered_rx) = oneshot::channel();
                let (release_tx, release_rx) = oneshot::channel();
                *self.gate.lock().unwrap() = Some((Some(entered_tx), Some(release_rx)));
                (entered_rx, release_tx)
            }
        }

        struct TestEnv {
            fixture: Arc<HostLeaseAuthorityFixture>,
            connection: Arc<ScopedConnectionCell>,
            host: Arc<TestWindowHost>,
            hidden: Arc<TestHiddenPurge>,
            seam: Arc<RuntimeSeam>,
            root: PathBuf,
        }

        impl TestEnv {
            async fn new() -> Self {
                let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
                let connection = Arc::new(ScopedConnectionCell::new());
                let snapshot = connection.publish_local("studio");
                fixture.set_snapshot(snapshot);
                let owner = Arc::new(
                    ScopedHostOwner::new_with_new_registry(fixture.coordinator()).unwrap(),
                );
                let root = std::env::temp_dir().join(format!(
                    "orqella-native-launch-integration-{}",
                    Uuid::new_v4().simple()
                ));
                std::fs::create_dir_all(&root).unwrap();
                let webkit_dir = root.join(WEBKIT_PROFILE_DIR_NAME);
                let mut profile = crate::Profile::default();
                let guard =
                    prepare_profile_port(&mut profile, &root.join("profile.json"), &webkit_dir)
                        .unwrap();
                let host = Arc::new(TestWindowHost::default());
                let hidden = Arc::new(TestHiddenPurge::default());
                let seam = Arc::new(RuntimeSeam {
                    runtime: AsyncMutex::new(None),
                    parts: StdMutex::new(Some(RuntimeParts {
                        owner,
                        guard,
                        webkit_dir,
                        connection: connection.clone(),
                        hidden: hidden.clone(),
                        host: host.clone(),
                    })),
                    gate: StdMutex::new(None),
                    calls: AtomicUsize::new(0),
                    starts: AtomicUsize::new(0),
                });
                Self {
                    fixture,
                    connection,
                    host,
                    hidden,
                    seam,
                    root,
                }
            }

            async fn shutdown(&self) {
                if let Some(runtime) = self.seam.runtime.lock().await.take() {
                    runtime.shutdown().await;
                }
                self.fixture.stop().await;
                let _ = std::fs::remove_dir_all(&self.root);
            }
        }

        struct HomeHubState {
            revision: String,
            machine: String,
            sessions: usize,
            hold_at: Option<usize>,
            entered: Option<oneshot::Sender<()>>,
            release: Option<oneshot::Receiver<()>>,
        }

        struct HomeHub {
            state: Arc<StdMutex<HomeHubState>>,
            port: u16,
            task: JoinHandle<()>,
        }

        impl Drop for HomeHub {
            fn drop(&mut self) {
                self.task.abort();
            }
        }

        impl HomeHub {
            async fn start() -> Self {
                let state = Arc::new(StdMutex::new(HomeHubState {
                    revision: "a".repeat(64),
                    machine: "studio".into(),
                    sessions: 0,
                    hold_at: None,
                    entered: None,
                    release: None,
                }));
                let session_state = state.clone();
                let info_state = state.clone();
                let app = Router::new()
                    .route(
                        "/",
                        get(|| async {
                            (
                                [(SET_COOKIE, "orqella_session=home-token; HttpOnly")],
                                "dashboard",
                            )
                        }),
                    )
                    .route(
                        "/__orqella/session",
                        get(move |headers: HeaderMap| {
                            let state = session_state.clone();
                            async move {
                                let gate = {
                                    let mut current = state.lock().unwrap();
                                    current.sessions += 1;
                                    if current.hold_at == Some(current.sessions) {
                                        current.hold_at = None;
                                        Some((current.entered.take(), current.release.take()))
                                    } else {
                                        None
                                    }
                                };
                                if let Some((entered, release)) = gate {
                                    if let Some(entered) = entered {
                                        let _ = entered.send(());
                                    }
                                    if let Some(release) = release {
                                        let _ = release.await;
                                    }
                                }
                                if headers.get("cookie").and_then(|value| value.to_str().ok())
                                    != Some("orqella_session=home-token")
                                {
                                    return StatusCode::UNAUTHORIZED.into_response();
                                }
                                let (revision, machine) = {
                                    let current = state.lock().unwrap();
                                    (current.revision.clone(), current.machine.clone())
                                };
                                axum::Json(serde_json::json!({
                                    "authenticated": true,
                                    "privileged": true,
                                    "dashboard": true,
                                    "reconnect_required": false,
                                    "session_revision": revision,
                                    "machine": machine,
                                }))
                                .into_response()
                            }
                        }),
                    )
                    .route(
                        "/api/v1/info",
                        get(move |headers: HeaderMap| {
                            let state = info_state.clone();
                            async move {
                                let current = state.lock().unwrap();
                                if headers.get("cookie").and_then(|value| value.to_str().ok())
                                    != Some("orqella_session=home-token")
                                    || headers
                                        .get("x-orqella-session-revision")
                                        .and_then(|value| value.to_str().ok())
                                        != Some(current.revision.as_str())
                                {
                                    return StatusCode::UNAUTHORIZED.into_response();
                                }
                                axum::Json(serde_json::json!({
                                    "config": { "machine_id": current.machine },
                                }))
                                .into_response()
                            }
                        }),
                    );
                let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
                let port = listener.local_addr().unwrap().port();
                let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
                Self { state, port, task }
            }

            fn revision(&self) -> String {
                self.state.lock().unwrap().revision.clone()
            }

            fn set_revision(&self, revision: &str) {
                self.state.lock().unwrap().revision = revision.to_owned();
            }

            fn hold_next_session(
                &self,
                offset: usize,
            ) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
                let (entered_tx, entered_rx) = oneshot::channel();
                let (release_tx, release_rx) = oneshot::channel();
                let mut current = self.state.lock().unwrap();
                current.hold_at = Some(current.sessions + offset);
                current.entered = Some(entered_tx);
                current.release = Some(release_rx);
                (entered_rx, release_tx)
            }
        }

        fn home_key(machine: &str, revision: &str) -> String {
            serde_json::to_string(&["remembered-v1", machine, revision]).unwrap()
        }

        struct GatewayHarness {
            env: Arc<TestEnv>,
            _app: Box<dyn Any>,
            gateway: Gateway,
            home: HomeHub,
            state: Arc<AppState>,
            client: reqwest::Client,
            cookie: String,
            token: String,
        }

        impl GatewayHarness {
            async fn start(env: Arc<TestEnv>) -> Self {
                let home = HomeHub::start().await;
                let gateway = Gateway::start(GatewayConfig {
                    bind: IpAddr::from([127, 0, 0, 1]),
                    port: 0,
                    shell_host: "orqella.localhost".into(),
                    upstream: Upstream::http("orqella.localhost", "127.0.0.1", home.port),
                    app_origins: Vec::new(),
                    origin_namespace: 0,
                })
                .await
                .unwrap();
                let mut state = AppState::new();
                state.scoped_connection = env.connection.clone();
                state.session.store(1, Ordering::SeqCst);
                *state.gateway_origin.lock().expect("gateway origin lock") =
                    Some(gateway.base_url.trim_end_matches('/').to_owned());
                let state = Arc::new(state);
                let app = mock_builder()
                    .manage(state.clone())
                    .build(mock_context(noop_assets()))
                    .unwrap();
                let handle = app.handle().clone();
                gateway.set_remembered_module_handler(handler_with_provider(
                    &handle,
                    &state,
                    &gateway.base_url,
                    "studio",
                    env.seam.provider(),
                ));
                let client = reqwest::Client::new();
                let response = client.get(gateway.base_url.clone()).send().await.unwrap();
                assert_eq!(response.status().as_u16(), 200);
                let cookie = response
                    .headers()
                    .get_all(RESPONSE_SET_COOKIE)
                    .iter()
                    .filter_map(|value| value.to_str().ok())
                    .find(|value| value.starts_with("orqella_session="))
                    .expect("shell cookie")
                    .split(';')
                    .next()
                    .unwrap()
                    .to_owned();
                let token = gateway
                    .shim_path()
                    .rsplit('/')
                    .next()
                    .expect("shim token")
                    .to_owned();
                Self {
                    env,
                    _app: Box::new(app),
                    gateway,
                    home,
                    state,
                    client,
                    cookie,
                    token,
                }
            }

            fn home_key(&self) -> String {
                home_key("studio", &self.home.revision())
            }

            async fn call(
                &self,
                command: &str,
                fields: serde_json::Value,
            ) -> (u16, serde_json::Value) {
                let mut body = serde_json::Map::new();
                body.insert("command".into(), serde_json::Value::String(command.into()));
                body.insert("home".into(), serde_json::Value::String(self.home_key()));
                if let serde_json::Value::Object(fields) = fields {
                    body.extend(fields);
                }
                let response = self
                    .client
                    .post(format!(
                        "{}__orqella/native/remembered-modules",
                        self.gateway.base_url
                    ))
                    .header("X-Orqella-Native", &self.token)
                    .header(COOKIE, &self.cookie)
                    .header(ORIGIN, self.gateway.base_url.trim_end_matches('/'))
                    .json(&serde_json::Value::Object(body))
                    .send()
                    .await
                    .unwrap();
                let status = response.status().as_u16();
                let value = response.json().await.unwrap_or(serde_json::Value::Null);
                (status, value)
            }

            async fn review_and_confirm(&self) -> Uuid {
                let (status, review) = self
                    .call(
                        "review",
                        serde_json::json!({"module": "sample", "label": "Sample"}),
                    )
                    .await;
                assert_eq!(status, 200, "{review}");
                let action = Uuid::parse_str(review["action"].as_str().unwrap()).unwrap();
                let (status, confirmed) = self
                    .call("confirm", serde_json::json!({"action": action}))
                    .await;
                assert_eq!(status, 200, "{confirmed}");
                assert_eq!(confirmed["phase"], "remembered");
                action
            }

            async fn shutdown(self) {
                self.gateway.stop().await;
                self.env.shutdown().await;
            }
        }

        #[tokio::test]
        async fn gateway_and_production_handler_run_real_review_confirm_focus_and_duplicate_open() {
            let env = Arc::new(TestEnv::new().await);
            let harness = GatewayHarness::start(env.clone()).await;
            let (status, availability) = harness.call("availability", serde_json::json!({})).await;
            assert_eq!(status, 200, "{availability}");
            assert_eq!(availability["available"], true);
            assert_eq!(availability["reason"], "ready");
            assert_eq!(env.seam.calls.load(Ordering::SeqCst), 0);
            assert_eq!(env.seam.starts.load(Ordering::SeqCst), 0);

            let action = harness.review_and_confirm().await;
            let (status, list) = harness.call("list", serde_json::json!({})).await;
            assert_eq!(status, 200, "{list}");
            assert_eq!(list.as_array().unwrap().len(), 1);
            assert_eq!(list[0]["action"], action.to_string());
            assert_eq!(list[0]["phase"], "remembered");
            assert_eq!(env.seam.calls.load(Ordering::SeqCst), 3);
            assert_eq!(env.seam.starts.load(Ordering::SeqCst), 1);

            let (status, opened) = harness
                .call(
                    "open",
                    serde_json::json!({"action": action, "module": "sample", "duplicate": false}),
                )
                .await;
            assert_eq!(status, 200, "{opened}");
            assert_eq!(opened["state"], "opened");
            assert_eq!(opened["action"], action.to_string());
            assert_eq!(env.host.opened.load(Ordering::SeqCst), 1);
            let runtime = env.seam.runtime.lock().await.clone().unwrap();
            assert_eq!(runtime.lifecycle().window_count(), 1);
            let server_calls_after_open = env.fixture.server_calls().len();

            let (status, focused) = harness
                .call(
                    "open",
                    serde_json::json!({"action": action, "module": "sample", "duplicate": false}),
                )
                .await;
            assert_eq!(status, 200, "{focused}");
            assert_eq!(focused["state"], "focused");
            assert_eq!(focused["action"], action.to_string());
            assert_eq!(env.host.presented.load(Ordering::SeqCst), 1);
            assert_eq!(env.host.opened.load(Ordering::SeqCst), 1);
            assert_eq!(env.fixture.server_calls().len(), server_calls_after_open);

            let (status, duplicate) = harness
                .call(
                    "open",
                    serde_json::json!({"action": action, "module": "sample", "duplicate": true}),
                )
                .await;
            assert_eq!(status, 200, "{duplicate}");
            assert_eq!(duplicate["state"], "opened");
            assert_eq!(duplicate["action"], action.to_string());
            assert_eq!(env.host.opened.load(Ordering::SeqCst), 2);
            assert_eq!(runtime.lifecycle().window_count(), 2);
            assert_eq!(
                harness.state.scoped_connection.snapshot().kind,
                ConnectionKind::Local
            );
            harness.shutdown().await;
        }

        #[tokio::test]
        async fn held_initialization_and_stale_context_prevent_new_stateful_work() {
            let env = Arc::new(TestEnv::new().await);
            let (entered, release) = env.seam.hold_next_init();
            let harness = GatewayHarness::start(env.clone()).await;
            let (status, _) = harness.call("availability", serde_json::json!({})).await;
            assert_eq!(status, 200);
            let pending = {
                let client = harness.client.clone();
                let url = format!(
                    "{}__orqella/native/remembered-modules",
                    harness.gateway.base_url
                );
                let body = serde_json::json!({
                    "command": "review",
                    "home": home_key("studio", &harness.home.revision()),
                    "module": "sample",
                    "label": "Sample",
                });
                let token = harness.token.clone();
                let cookie = harness.cookie.clone();
                let origin = harness.gateway.base_url.trim_end_matches('/').to_owned();
                tokio::spawn(async move {
                    let response = client
                        .post(url)
                        .header("X-Orqella-Native", token)
                        .header(COOKIE, cookie)
                        .header(ORIGIN, origin)
                        .json(&body)
                        .send()
                        .await
                        .unwrap();
                    let status = response.status().as_u16();
                    let value: serde_json::Value = response.json().await.unwrap();
                    (status, value)
                })
            };
            tokio::time::timeout(Duration::from_secs(3), entered)
                .await
                .expect("provider initialization entered")
                .unwrap();
            harness.home.set_revision(&"b".repeat(64));
            let _ = release.send(());
            let (status, value) = tokio::time::timeout(Duration::from_secs(3), pending)
                .await
                .expect("held initialization response")
                .unwrap();
            assert_eq!(status, 409, "{value}");
            assert_eq!(value["error"]["code"], "connection_changed");
            assert!(
                env.fixture
                    .coordinator()
                    .approval_summaries()
                    .unwrap()
                    .is_empty()
            );
            assert_eq!(env.host.opened.load(Ordering::SeqCst), 0);
            if let Some(runtime) = env.seam.runtime.lock().await.clone() {
                assert_eq!(runtime.lifecycle().window_count(), 0);
            }
            harness.shutdown().await;
        }

        #[tokio::test]
        async fn held_confirm_and_forget_reject_stale_context_before_commit_or_purge() {
            let env = Arc::new(TestEnv::new().await);
            let harness = GatewayHarness::start(env.clone()).await;
            let (status, review) = harness
                .call(
                    "review",
                    serde_json::json!({"module": "sample", "label": "Sample"}),
                )
                .await;
            assert_eq!(status, 200, "{review}");
            let action = Uuid::parse_str(review["action"].as_str().unwrap()).unwrap();
            let commits_before = env
                .fixture
                .server_calls()
                .iter()
                .filter(|call| call.path == "/api/v1/views/approvals/commit")
                .count();
            let (entered, release) = harness.home.hold_next_session(4);
            let pending = {
                let client = harness.client.clone();
                let url = format!(
                    "{}__orqella/native/remembered-modules",
                    harness.gateway.base_url
                );
                let body = serde_json::json!({
                    "command": "confirm",
                    "home": home_key("studio", &harness.home.revision()),
                    "action": action,
                });
                let token = harness.token.clone();
                let cookie = harness.cookie.clone();
                let origin = harness.gateway.base_url.trim_end_matches('/').to_owned();
                tokio::spawn(async move {
                    let response = client
                        .post(url)
                        .header("X-Orqella-Native", token)
                        .header(COOKIE, cookie)
                        .header(ORIGIN, origin)
                        .json(&body)
                        .send()
                        .await
                        .unwrap();
                    let status = response.status().as_u16();
                    let value: serde_json::Value = response.json().await.unwrap();
                    (status, value)
                })
            };
            tokio::time::timeout(Duration::from_secs(3), entered)
                .await
                .expect("confirm guard entered")
                .unwrap();
            harness.home.set_revision(&"c".repeat(64));
            let _ = release.send(());
            let (status, value) = tokio::time::timeout(Duration::from_secs(3), pending)
                .await
                .expect("held confirm response")
                .unwrap();
            assert_eq!(status, 409, "{value}");
            assert_eq!(value["error"]["code"], "connection_changed");
            let commits_after = env
                .fixture
                .server_calls()
                .iter()
                .filter(|call| call.path == "/api/v1/views/approvals/commit")
                .count();
            assert_eq!(
                commits_after, commits_before,
                "stale confirm must not commit"
            );
            assert!(
                env.fixture
                    .coordinator()
                    .approval_summaries()
                    .unwrap()
                    .is_empty(),
                "pending local review was not retired"
            );
            assert_eq!(env.host.opened.load(Ordering::SeqCst), 0);
            harness.shutdown().await;

            // Fresh harness for a remembered action, then hold the lifecycle
            // forget guard before begin_forget.
            let env2 = Arc::new(TestEnv::new().await);
            let harness2 = GatewayHarness::start(env2.clone()).await;
            let action2 = harness2.review_and_confirm().await;
            let revokes_before = env2
                .fixture
                .server_calls()
                .iter()
                .filter(|call| call.path == "/api/v1/views/approvals/revoke")
                .count();
            let (entered, release) = harness2.home.hold_next_session(5);
            let pending = {
                let client = harness2.client.clone();
                let url = format!(
                    "{}__orqella/native/remembered-modules",
                    harness2.gateway.base_url
                );
                let body = serde_json::json!({
                    "command": "forget",
                    "home": home_key("studio", &harness2.home.revision()),
                    "action": action2,
                });
                let token = harness2.token.clone();
                let cookie = harness2.cookie.clone();
                let origin = harness2.gateway.base_url.trim_end_matches('/').to_owned();
                tokio::spawn(async move {
                    let response = client
                        .post(url)
                        .header("X-Orqella-Native", token)
                        .header(COOKIE, cookie)
                        .header(ORIGIN, origin)
                        .json(&body)
                        .send()
                        .await
                        .unwrap();
                    let status = response.status().as_u16();
                    let value: serde_json::Value = response.json().await.unwrap();
                    (status, value)
                })
            };
            tokio::time::timeout(Duration::from_secs(3), entered)
                .await
                .expect("forget guard entered")
                .unwrap();
            harness2.home.set_revision(&"d".repeat(64));
            let _ = release.send(());
            let (status, value) = tokio::time::timeout(Duration::from_secs(3), pending)
                .await
                .expect("held forget response")
                .unwrap();
            assert_eq!(status, 409, "{value}");
            assert_eq!(value["error"]["code"], "connection_changed");
            let summaries = env2.fixture.coordinator().approval_summaries().unwrap();
            assert_eq!(summaries.len(), 1);
            assert!(matches!(
                summaries[0].state,
                ApprovalState::Remembered { .. }
            ));
            assert_eq!(env2.hidden.calls.load(Ordering::SeqCst), 0);
            let revokes_after = env2
                .fixture
                .server_calls()
                .iter()
                .filter(|call| call.path == "/api/v1/views/approvals/revoke")
                .count();
            assert_eq!(revokes_after, revokes_before);
            assert_eq!(env2.host.opened.load(Ordering::SeqCst), 0);
            harness2.shutdown().await;
        }

        #[tokio::test]
        async fn held_open_rejects_stale_context_before_new_grant_or_window() {
            let env = Arc::new(TestEnv::new().await);
            let harness = GatewayHarness::start(env.clone()).await;
            let action = harness.review_and_confirm().await;
            let renew_before = env
                .fixture
                .server_calls()
                .iter()
                .filter(|call| call.path == "/__orqella/approvals/v1/renew")
                .count();
            let (entered, release) = harness.home.hold_next_session(8);
            let pending = {
                let client = harness.client.clone();
                let url = format!(
                    "{}__orqella/native/remembered-modules",
                    harness.gateway.base_url
                );
                let body = serde_json::json!({
                    "command": "open",
                    "home": home_key("studio", &harness.home.revision()),
                    "action": action,
                    "module": "sample",
                    "duplicate": false,
                });
                let token = harness.token.clone();
                let cookie = harness.cookie.clone();
                let origin = harness.gateway.base_url.trim_end_matches('/').to_owned();
                tokio::spawn(async move {
                    let response = client
                        .post(url)
                        .header("X-Orqella-Native", token)
                        .header(COOKIE, cookie)
                        .header(ORIGIN, origin)
                        .json(&body)
                        .send()
                        .await
                        .unwrap();
                    let status = response.status().as_u16();
                    let value: serde_json::Value = response.json().await.unwrap();
                    (status, value)
                })
            };
            tokio::time::timeout(Duration::from_secs(3), entered)
                .await
                .expect("open guard entered")
                .unwrap();
            harness.home.set_revision(&"e".repeat(64));
            let _ = release.send(());
            let (status, value) = tokio::time::timeout(Duration::from_secs(3), pending)
                .await
                .expect("held open response")
                .unwrap();
            assert_eq!(status, 409, "{value}");
            assert_eq!(value["error"]["code"], "connection_changed");
            let renew_after = env
                .fixture
                .server_calls()
                .iter()
                .filter(|call| call.path == "/__orqella/approvals/v1/renew")
                .count();
            assert_eq!(
                renew_after, renew_before,
                "stale open must not request a grant"
            );
            assert_eq!(env.host.opened.load(Ordering::SeqCst), 0);
            let runtime = env.seam.runtime.lock().await.clone().unwrap();
            assert_eq!(runtime.lifecycle().window_count(), 0);
            let summaries = env.fixture.coordinator().approval_summaries().unwrap();
            assert!(matches!(
                summaries[0].state,
                ApprovalState::Remembered { .. }
            ));
            harness.shutdown().await;
        }

        #[tokio::test]
        async fn accepted_commit_after_guard_rotation_reconciles_truthfully_without_replay() {
            let env = Arc::new(TestEnv::new().await);
            let harness = GatewayHarness::start(env.clone()).await;
            let (status, review) = harness
                .call(
                    "review",
                    serde_json::json!({"module": "sample", "label": "Sample"}),
                )
                .await;
            assert_eq!(status, 200, "{review}");
            let action = Uuid::parse_str(review["action"].as_str().unwrap()).unwrap();
            let (commit_entered, commit_release) = env.fixture.hold_next_commit();
            let pending = {
                let client = harness.client.clone();
                let url = format!(
                    "{}__orqella/native/remembered-modules",
                    harness.gateway.base_url
                );
                let body = serde_json::json!({
                    "command": "confirm",
                    "home": home_key("studio", &harness.home.revision()),
                    "action": action,
                });
                let token = harness.token.clone();
                let cookie = harness.cookie.clone();
                let origin = harness.gateway.base_url.trim_end_matches('/').to_owned();
                tokio::spawn(async move {
                    let response = client
                        .post(url)
                        .header("X-Orqella-Native", token)
                        .header(COOKIE, cookie)
                        .header(ORIGIN, origin)
                        .json(&body)
                        .send()
                        .await
                        .unwrap();
                    let status = response.status().as_u16();
                    let value: serde_json::Value = response.json().await.unwrap();
                    (status, value)
                })
            };
            tokio::time::timeout(Duration::from_secs(3), commit_entered)
                .await
                .expect("commit entered")
                .unwrap();
            harness.home.set_revision(&"f".repeat(64));
            let _ = commit_release.send(());
            let (status, value) = tokio::time::timeout(Duration::from_secs(3), pending)
                .await
                .expect("commit response")
                .unwrap();
            assert_eq!(status, 409, "{value}");
            assert_eq!(value["error"]["code"], "connection_changed");
            let summaries = env.fixture.coordinator().approval_summaries().unwrap();
            assert_eq!(summaries.len(), 1);
            assert!(matches!(
                summaries[0].state,
                ApprovalState::Remembered { .. }
            ));
            let commits = env
                .fixture
                .server_calls()
                .iter()
                .filter(|call| call.path == "/api/v1/views/approvals/commit")
                .count();
            assert_eq!(commits, 1, "accepted commit must not replay");

            let (status, list) = harness.call("list", serde_json::json!({})).await;
            assert_eq!(status, 200, "{list}");
            assert_eq!(list.as_array().unwrap().len(), 1);
            assert_eq!(list[0]["action"], action.to_string());
            assert_eq!(list[0]["phase"], "remembered");
            let (status, reconcile) = harness
                .call("reconcile", serde_json::json!({"action": action}))
                .await;
            assert_eq!(status, 200, "{reconcile}");
            assert_eq!(reconcile["action"], action.to_string());
            assert_eq!(reconcile["phase"], "remembered");
            harness.shutdown().await;
        }

        #[tokio::test]
        async fn stale_cancel_at_lifecycle_guard_retires_only_exact_pending_review() {
            let env = Arc::new(TestEnv::new().await);
            let harness = GatewayHarness::start(env.clone()).await;
            let remembered_action = harness.review_and_confirm().await;
            let (status, review) = harness
                .call(
                    "review",
                    serde_json::json!({"module": "sample", "label": "Second"}),
                )
                .await;
            assert_eq!(status, 200, "{review}");
            let pending_action = Uuid::parse_str(review["action"].as_str().unwrap()).unwrap();
            assert_ne!(remembered_action, pending_action);
            let revokes_before = env
                .fixture
                .server_calls()
                .iter()
                .filter(|call| call.path == "/api/v1/views/approvals/revoke")
                .count();
            let (entered, release) = harness.home.hold_next_session(5);
            let pending = {
                let client = harness.client.clone();
                let url = format!(
                    "{}__orqella/native/remembered-modules",
                    harness.gateway.base_url
                );
                let body = serde_json::json!({
                    "command": "cancel",
                    "home": home_key("studio", &harness.home.revision()),
                    "action": pending_action,
                });
                let token = harness.token.clone();
                let cookie = harness.cookie.clone();
                let origin = harness.gateway.base_url.trim_end_matches('/').to_owned();
                tokio::spawn(async move {
                    let response = client
                        .post(url)
                        .header("X-Orqella-Native", token)
                        .header(COOKIE, cookie)
                        .header(ORIGIN, origin)
                        .json(&body)
                        .send()
                        .await
                        .unwrap();
                    let status = response.status().as_u16();
                    let value: serde_json::Value = response.json().await.unwrap();
                    (status, value)
                })
            };
            tokio::time::timeout(Duration::from_secs(3), entered)
                .await
                .expect("cancel lifecycle guard entered")
                .unwrap();
            harness.home.set_revision(&"1".repeat(64));
            let _ = release.send(());
            let (status, value) = tokio::time::timeout(Duration::from_secs(3), pending)
                .await
                .expect("held cancel response")
                .unwrap();
            assert_eq!(status, 409, "{value}");
            assert_eq!(value["error"]["code"], "connection_changed");
            let summaries = env.fixture.coordinator().approval_summaries().unwrap();
            assert_eq!(summaries.len(), 1);
            assert_eq!(summaries[0].action, remembered_action);
            assert!(matches!(
                summaries[0].state,
                ApprovalState::Remembered { .. }
            ));
            assert!(matches!(
                env.fixture
                    .coordinator()
                    .approval_summary(pending_action)
                    .unwrap()
                    .unwrap()
                    .state,
                ApprovalState::ForgottenLocalOnly
            ));
            assert_eq!(env.hidden.calls.load(Ordering::SeqCst), 0);
            let revokes_after = env
                .fixture
                .server_calls()
                .iter()
                .filter(|call| call.path == "/api/v1/views/approvals/revoke")
                .count();
            assert_eq!(revokes_after, revokes_before);
            assert_eq!(env.host.opened.load(Ordering::SeqCst), 0);
            harness.shutdown().await;
        }
    }
}
