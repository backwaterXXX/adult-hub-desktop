//! Connection diagnostics: the probes behind Settings → Integrations and the
//! resolver/HTTP-trust installers. Shared types stay in `super`.

mod checks;
mod diagnostics;
mod handlers;
mod probes;
mod redact;
mod urls;

pub(super) use handlers::install_settings_resolver_handlers;
