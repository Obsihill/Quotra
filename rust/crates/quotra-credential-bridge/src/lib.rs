//! Explicit composition of Rust-specific settings and read-only provider sources.
//! See README for coordination, secret handling and OS limitations.
use quotra_credential_store::{Error, Indeterminate, Provider, RawReader, RawStore, Store};
use quotra_provider_settings::UncertainSettings;
use quotra_provider_sources::{ProviderSource, SharedStore, SharedTransport};
use quotra_providers::{
    auth::{CredentialStore, COMMAND_CODE_RESOURCE, OPENCODE_RESOURCE},
    http::{Request, Response, Transport},
    ProviderError,
};
use std::sync::Arc;
use zeroize::Zeroizing;

/// A shared handle to exactly the raw backend supplied to the integration.
/// Construction and cloning are inert. Do not log raw data.
pub struct SharedRaw<R>(Arc<R>);
impl<R> Clone for SharedRaw<R> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}
impl<R: RawReader> RawReader for SharedRaw<R> {
    fn read(&self, provider: Provider) -> Result<Option<Zeroizing<Vec<u8>>>, Error> {
        self.0.read(provider)
    }
}
impl<R: RawStore> RawStore for SharedRaw<R> {
    fn write(&self, provider: Provider, blob: &[u8]) -> Result<(), Indeterminate> {
        self.0.write(provider, blob)
    }
    fn delete(&self, provider: Provider) -> Result<(), Indeterminate> {
        self.0.delete(provider)
    }
}

/// Read-only implementation for usage. Resource strings are logical selectors only;
/// they are never passed to an OS API. Mutations must go through UncertainSettings.
pub struct ReadOnlyCredentials<R> {
    store: Store<SharedRaw<R>>,
}
fn target(resource: &str) -> Result<Provider, ProviderError> {
    match resource {
        COMMAND_CODE_RESOURCE => Ok(Provider::CommandCode),
        OPENCODE_RESOURCE => Ok(Provider::OpenCodeGo),
        _ => Err(ProviderError("Unsupported credential resource".into())),
    }
}
impl<R: RawStore> CredentialStore for ReadOnlyCredentials<R> {
    fn load(&self, resource: &str) -> Result<Option<String>, ProviderError> {
        self.store
            .load(target(resource)?)
            .map(|value| value.map(|key| key.to_string()))
            .map_err(|_| ProviderError("Credential storage unavailable or invalid".into()))
    }
    fn save(&self, _: &str, _: &str) -> Result<(), ProviderError> {
        Err(ProviderError(
            "Usage credential adapter is read-only".into(),
        ))
    }
    fn delete(&self, _: &str) -> Result<(), ProviderError> {
        Err(ProviderError(
            "Usage credential adapter is read-only".into(),
        ))
    }
}

/// Shared transport; the caller must provide a trusted non-logging implementation.
pub struct SharedHttp<T>(Arc<T>);
impl<T: Transport> Transport for SharedHttp<T> {
    fn get(&self, request: Request<'_>) -> Result<Response, ProviderError> {
        self.0.get(request)
    }
}

/// Constructs one settings instance and two sources over one exact raw backend.
/// Construction performs no IO. Share this instance for all settings actions.
pub struct Integration<R, T> {
    settings: UncertainSettings<SharedRaw<R>, SharedHttp<T>>,
    credentials: Arc<ReadOnlyCredentials<R>>,
    command_code: ProviderSource,
    opencode: ProviderSource,
}
impl<R: RawStore + Send + Sync + 'static, T: Transport + Send + Sync + 'static> Integration<R, T> {
    pub fn new(raw: R, transport: T) -> Self {
        let raw = SharedRaw(Arc::new(raw));
        let http = Arc::new(transport);
        let credentials = Arc::new(ReadOnlyCredentials {
            store: Store::new(raw.clone()),
        });
        let source_store: SharedStore = credentials.clone();
        let source_http: SharedTransport = Arc::new(SharedHttp(Arc::clone(&http)));
        let command_code = ProviderSource::command_code(source_http.clone(), source_store.clone());
        let opencode = ProviderSource::opencode_go(source_http, source_store);
        Self {
            settings: UncertainSettings::new(raw, SharedHttp(http)),
            credentials,
            command_code,
            opencode,
        }
    }
    pub fn settings(&self) -> &UncertainSettings<SharedRaw<R>, SharedHttp<T>> {
        &self.settings
    }
    pub fn credentials(&self) -> &ReadOnlyCredentials<R> {
        &self.credentials
    }
    /// Clones share the underlying one-in-flight source gate.
    pub fn command_code_source(&self) -> ProviderSource {
        self.command_code.clone()
    }
    /// Clones share the underlying one-in-flight source gate.
    pub fn opencode_source(&self) -> ProviderSource {
        self.opencode.clone()
    }
}
