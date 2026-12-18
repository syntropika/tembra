//! Share compiled machine code without sharing Orb heaps or capabilities.
use crate::providers::Providers;
use crate::{adapter, failure};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::sync::{
    Arc, LazyLock, Mutex, Weak,
    atomic::{AtomicUsize, Ordering},
};
use tembra::{Orb, Result};
use wasmtime::{Module, component::Component};

/// Console output is attributed by the host, never by a guest-provided Orb name: the runtime's
/// record, which a native Orb's log takes too.
pub use tembra::LogRecord;

pub(crate) type LogSink = Arc<dyn Fn(&LogRecord) + Send + Sync>;

/// Route every Wasmtime compilation through bounded workers without starting the host's global pool.
fn compile<T: Send>(work: impl FnOnce() -> wasmtime::Result<T> + Send) -> Result<T> {
    static COMPILER: LazyLock<std::result::Result<rayon::ThreadPool, rayon::ThreadPoolBuildError>> =
        LazyLock::new(|| {
            rayon::ThreadPoolBuilder::new()
                .num_threads(
                    std::thread::available_parallelism().map_or(1, |count| count.get().min(4)),
                )
                .thread_name(|index| format!("tembra-compile-{index}"))
                .build()
        });
    COMPILER
        .as_ref()
        .map_err(failure)?
        .install(work)
        .map_err(failure)
}

/// Bounds apply to each interpreter instance and each exported callback.
#[derive(Clone, Copy, Debug, serde::Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct Limits {
    /// Defaults to 128 MiB to fit a small interpreter and its guest heap.
    pub memory_bytes: usize,
    /// Defaults to 100 million Wasmtime fuel units to bound guest computation.
    pub fuel: u64,
    /// Defaults to 8 MiB to bound allocations at the worker boundary.
    pub packet_bytes: usize,
    /// Fallback callback deadline in milliseconds when the caller provides none.
    /// The default allows 30 seconds for ordinary callbacks that wait on host I/O.
    pub timeout_ms: u64,
}

impl Default for Limits {
    /// Supply bounded defaults suitable for a small interpreted Orb.
    fn default() -> Self {
        Self {
            memory_bytes: 128 << 20,
            fuel: 100_000_000,
            packet_bytes: 8 << 20,
            timeout_ms: 30_000,
        }
    }
}

/// A reusable compiled interpreter; each prepared Orb receives a separate Store and VM.
#[derive(Clone)]
pub struct Engine {
    pub(crate) engine: wasmtime::Engine,
    /// Reusable interpreter core module; each source Orb instantiates it in its own Store.
    pub(crate) interpreter: Option<Arc<Module>>,
    compiled: Arc<Mutex<BTreeMap<[u8; 32], Weak<Component>>>>,
    pub(crate) limits: Limits,
    pub(crate) http_idle_timeout: std::time::Duration,
    pub(crate) providers: Providers,
    pub(crate) active_instances: Arc<AtomicUsize>,
    /// Exported WIT resources held in compiled Stores on behalf of native owners.
    pub(crate) live_resources: Arc<AtomicUsize>,
    pub(crate) logger: Option<LogSink>,
    /// Open host files shared by every source Orb in the process: owned descriptors plus
    /// upstream stream objects that keep a file open after their descriptor is dropped.
    pub(crate) open_files: FileBudget,
    /// The private socket stream adapter of source Orbs, compiled on first use.
    pub(crate) stream_adapter: Arc<crate::worker::StreamAdapter>,
}

/// The process-wide open-file pool and the private share each source revision may hold of it.
#[derive(Clone)]
pub(crate) struct FileBudget {
    pub(crate) process: Arc<tokio::sync::Semaphore>,
    /// Permits one revision may hold at once: an eighth of the pool, at least one, so a single
    /// Orb that hoards descriptors or streams cannot refuse every other Orb's files.
    pub(crate) share: usize,
}

impl FileBudget {
    /// A pool of `total` permits with the standard per-revision share.
    pub(crate) fn new(total: usize) -> Self {
        Self {
            process: Arc::new(tokio::sync::Semaphore::new(total)),
            share: (total / 8).max(1),
        }
    }
}

/// Upper bound of the process-wide open-file budget of source Orbs; each Orb additionally has
/// its own logical handle limit.
pub(crate) const OPEN_FILES: usize = 512;

/// One budget for every Engine in the process, sized to a quarter of the current soft
/// descriptor limit (read, never changed) so other host descriptors keep headroom; e.g. 64 on
/// a default iOS soft limit of 256. Covers source Orbs only; see the Phase 2 FD note for
/// compiled components.
pub(crate) fn open_files() -> FileBudget {
    static FILES: std::sync::OnceLock<FileBudget> = std::sync::OnceLock::new();
    FILES
        .get_or_init(|| FileBudget::new(open_file_limit()))
        .clone()
}

fn open_file_limit() -> usize {
    #[cfg(unix)]
    {
        let mut limit = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: getrlimit only writes the provided, properly aligned struct.
        if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) } == 0
            && limit.rlim_cur != libc::RLIM_INFINITY
        {
            return usize::try_from(limit.rlim_cur / 4)
                .unwrap_or(OPEN_FILES)
                .clamp(16, OPEN_FILES);
        }
    }
    OPEN_FILES
}

impl Engine {
    /// Configure Wasmtime limits without loading an interpreter for compiled-only hosts.
    pub fn new(limits: Limits) -> Result<Self> {
        Self::configured(limits, cfg!(target_os = "ios"))
    }

    /// Execute portable bytecode without allocating executable native memory.
    pub fn interpreted(limits: Limits) -> Result<Self> {
        Self::configured(limits, true)
    }

    /// Share the same limits and capabilities across native and interpreted execution.
    fn configured(limits: Limits, interpreted: bool) -> Result<Self> {
        if limits.memory_bytes < 2 << 20
            || limits.memory_bytes > u32::MAX as usize
            || limits.fuel == 0
            || limits.packet_bytes == 0
            || limits.timeout_ms == 0
            || std::time::Instant::now()
                .checked_add(std::time::Duration::from_millis(limits.timeout_ms))
                .is_none()
        {
            return Err(failure(
                "interpreter limits must be positive and the Wasm memory bound must fit wasm32 with at least 2 MiB",
            ));
        }
        let mut config = wasmtime::Config::new();
        config.wasm_component_model_async(true).consume_fuel(true);
        if interpreted {
            config
                .target(if cfg!(target_pointer_width = "64") {
                    "pulley64"
                } else {
                    "pulley32"
                })
                .map_err(failure)?;
        }
        let engine = wasmtime::Engine::new(&config).map_err(failure)?;
        Ok(Self {
            engine,
            interpreter: None,
            compiled: Arc::default(),
            limits,
            http_idle_timeout: crate::http::DEFAULT_IDLE_TIMEOUT,
            providers: Providers::default(),
            active_instances: Arc::default(),
            live_resources: Arc::default(),
            logger: None,
            open_files: open_files(),
            stream_adapter: Arc::default(),
        })
    }

    /// Set the maximum idle time for WASI HTTP reads on this engine.
    /// Shorter guest read timeouts still apply. The default is five minutes,
    /// matching the five-minute stream idle default used by Codex.
    pub fn http_idle_timeout(mut self, timeout: std::time::Duration) -> Result<Self> {
        if timeout.is_zero() || std::time::Instant::now().checked_add(timeout).is_none() {
            return Err(tembra::Error::invalid(
                tembra::core::Reason::Deadline,
                "HTTP idle timeout must be positive and fit the monotonic clock",
            ));
        }
        self.http_idle_timeout = timeout;
        Ok(self)
    }

    /// Count live Wasm Stores retained by this engine's prepared or installed Orbs.
    pub fn instances(&self) -> usize {
        self.active_instances.load(Ordering::Acquire)
    }

    /// Count exported WIT resources that compiled Stores still hold in their tables for an
    /// owner. An instance stops counting when it leaves its table, which happens before its
    /// destructor runs, or when its Store is torn down. This is a leak diagnostic, not evidence
    /// that destructors succeeded: a failed destructor quarantines its revision and is reported
    /// through that cause and the engine's log.
    pub fn resources(&self) -> usize {
        self.live_resources.load(Ordering::Acquire)
    }

    /// Count compiled components retained by this engine's prepared or installed Orbs. The Orbs
    /// loaded from one artifact share one, compiled by the first load and kept while any of their
    /// Stores lives.
    pub fn components(&self) -> usize {
        self.compiled
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .filter(|component| component.strong_count() != 0)
            .count()
    }

    /// Receive attributed guest diagnostics without allowing observer panics to interrupt execution.
    /// Wall clock for `wasi:clocks/system-clock` and granted source built-ins; one fresh
    /// instance per Store.
    pub fn wall_clock<C: crate::HostWallClock + 'static>(
        mut self,
        factory: impl Fn() -> C + Send + Sync + 'static,
    ) -> Self {
        self.providers.system.wall = Some(Arc::new(move || Box::new(factory())));
        self
    }

    /// Monotonic clock for `wasi:clocks/monotonic-clock` and granted source built-ins.
    pub fn monotonic_clock<C: crate::HostMonotonicClock + 'static>(
        mut self,
        factory: impl Fn() -> C + Send + Sync + 'static,
    ) -> Self {
        self.providers.system.monotonic = Some(Arc::new(move || Box::new(factory())));
        self
    }

    /// Cryptographically secure source for `wasi:random/random`; must be a CSPRNG.
    pub fn secure_random<R: crate::Rng + Send + 'static>(
        mut self,
        factory: impl Fn() -> R + Send + Sync + 'static,
    ) -> Self {
        self.providers.system.secure = Some(Arc::new(move |context| {
            context.secure_random(factory());
        }));
        self
    }

    /// Insecure source for `wasi:random/insecure`.
    pub fn insecure_random<R: crate::Rng + Send + 'static>(
        mut self,
        factory: impl Fn() -> R + Send + Sync + 'static,
    ) -> Self {
        self.providers.system.insecure = Some(Arc::new(move |context| {
            context.insecure_random(factory());
        }));
        self
    }

    /// Seed for `wasi:random/insecure-seed` and the random-granted source built-in PRNG.
    pub fn insecure_random_seed(
        mut self,
        factory: impl Fn() -> u128 + Send + Sync + 'static,
    ) -> Self {
        self.providers.system.seed = Some(Arc::new(factory));
        self
    }

    pub fn on_log(mut self, sink: impl Fn(&LogRecord) + Send + Sync + 'static) -> Self {
        self.logger = Some(Arc::new(sink));
        self
    }

    /// Register a directory provider without exposing it to any Orb until installation grants it.
    pub fn filesystem(
        mut self,
        name: impl Into<String>,
        directory: impl Into<std::path::PathBuf>,
    ) -> Result<Self> {
        let name = name.into();
        if name.trim().is_empty()
            || name == tembra_contracts::HTTP_HANDLER
            || self.providers.filesystem.contains_key(&name)
        {
            return Err(failure(
                "filesystem provider names must be nonempty, unique and not reserved",
            ));
        }
        self.providers.filesystem.insert(name, directory.into());
        Ok(self)
    }

    /// Register the host's TCP transport without granting any Orb a destination.
    pub fn network(mut self, name: impl Into<String>) -> Result<Self> {
        let name = name.into();
        if name.trim().is_empty()
            || name == tembra_contracts::HTTP_HANDLER
            || !self.providers.network.insert(name)
        {
            return Err(failure(
                "network provider names must be nonempty, unique and not reserved",
            ));
        }
        Ok(self)
    }

    /// Compile reusable interpreter code for source Orbs without changing earlier engine clones.
    /// The module must match the private interpreter ABI and its exact import allowlist.
    pub fn interpreter(mut self, module: &[u8]) -> Result<Self> {
        if self.interpreter.is_some() {
            return Err(failure("interpreter is already configured"));
        }
        let module = compile(|| Module::new(&self.engine, module))?;
        crate::worker::check(&module).map_err(failure)?;
        self.interpreter = Some(Arc::new(module));
        Ok(self)
    }

    /// Compile the bundled TypeScript interpreter for this engine using the private ABI checks.
    #[cfg(feature = "embedded-interpreter")]
    pub fn embedded_interpreter(self) -> Result<Self> {
        self.interpreter(include_bytes!("../interpreter.wasm"))
    }

    /// Reuse live compiled code while fresh Stores retain all mutable state and permissions.
    pub(crate) fn compiled(&self, bytes: &[u8]) -> Result<Arc<Component>> {
        let key: [u8; 32] = Sha256::digest(bytes).into();
        let mut cache = self.compiled.lock().map_err(failure)?;
        if let Some(component) = cache.get(&key).and_then(Weak::upgrade) {
            return Ok(component);
        }
        cache.retain(|_, component| component.strong_count() != 0);
        let component = Arc::new(compile(|| Component::new(&self.engine, bytes))?);
        cache.insert(key, Arc::downgrade(&component));
        Ok(component)
    }

    /// Materialize one closed artifact through the common native Orb installation model.
    pub fn load(&self, bytes: &[u8], install: crate::Install) -> Result<Orb> {
        let artifact = tembra_contracts::Artifact::decode(bytes).map_err(failure)?;
        let bindings = artifact.contract.providers_with_denials(
            &install.requires,
            &install.grants,
            &install.denied_imports,
        )?;
        let port = self.open(
            &artifact,
            &bindings,
            &install.grants,
            &install.cli,
            crate::port::Transport::Capabilities,
        )?;
        adapter::orb(
            port.metadata,
            port.session,
            port.services,
            artifact.contract.clone(),
            &bindings,
            port.hooks,
            port.ingress,
            (
                matches!(
                    artifact.implementation,
                    tembra_contracts::ArtifactImplementation::Component(_)
                ),
                port.capabilities,
            ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cloned_engines_reuse_live_code_without_mutating_each_others_configuration() {
        let engine = Engine::new(Limits::default()).unwrap();
        let bytes = b"\0asm\x0d\0\x01\0";
        let first = engine.compiled(bytes).unwrap();
        let clone = engine.clone();
        let second = clone.compiled(bytes).unwrap();
        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(engine.instances(), 0);
    }

    /// A second load of an artifact finds the component its first load compiled, which the
    /// loaded Orb keeps in the cache, and each Orb keeps it while the other is dropped.
    #[test]
    fn loads_of_one_artifact_share_one_compiled_component() {
        let contract = tembra_contracts::Contract::from_source(
            "probe.wit",
            "package example:probe@1.0.0;
             interface probe { ping: func() -> u32; }
             world app { export probe; }",
            None,
        )
        .unwrap();
        let component = wat::parse_str(
            r#"(component
              (core module $m (func (export "ping") (result i32) i32.const 7))
              (core instance $i (instantiate $m))
              (func $ping (result u32) (canon lift (core func $i "ping")))
              (instance $probe (export "ping" (func $ping)))
              (export "example:probe/probe@1.0.0" (instance $probe)))"#,
        )
        .unwrap();
        let artifact = contract
            .component_artifact(&component, "probe", 1, &Default::default())
            .unwrap();
        let engine = Engine::new(Limits::default()).unwrap();
        let first = engine.load(&artifact, crate::Install::default()).unwrap();
        assert_eq!((engine.instances(), engine.components()), (1, 1));
        let second = engine.load(&artifact, crate::Install::default()).unwrap();
        assert_eq!((engine.instances(), engine.components()), (2, 1));
        // Had the second load compiled the artifact again, the cache would keep only its copy,
        // which dropping the second Orb would release.
        drop(second);
        assert_eq!((engine.instances(), engine.components()), (1, 1));
        drop(first);
        assert_eq!((engine.instances(), engine.components()), (0, 0));
    }

    #[test]
    fn interpreters_must_be_core_modules_matching_the_private_abi() {
        let engine = Engine::new(Limits::default()).unwrap();
        // A component, or a core module without the ABI exports, is refused before use.
        for bytes in [&b"\0asm\x0d\0\x01\0"[..], &b"\0asm\x01\0\0\0"[..]] {
            assert!(engine.clone().interpreter(bytes).is_err());
        }
        assert!(engine.interpreter.is_none());
    }

    #[cfg(not(feature = "embedded-interpreter"))]
    #[test]
    fn external_interpreter_stays_out_of_the_test_executable() {
        let bytes =
            std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/interpreter.wasm")).unwrap();
        let executable = std::fs::read(std::env::current_exe().unwrap()).unwrap();
        assert!(
            !executable
                .windows(bytes.len())
                .any(|window| window == bytes),
            "the interpreter is embedded without the feature"
        );
        Engine::new(Limits::default())
            .unwrap()
            .interpreter(&bytes)
            .unwrap();
    }

    #[test]
    fn engines_with_a_different_wasi_schema_are_refused_before_instantiation() {
        let namespace = format!("{}-different", crate::abi::IMPORT_MODULE);
        let module = wat::parse_str(format!(
            "(module (import {namespace:?} \"sync\" (func (param i32 i32) (result i32))))"
        ))
        .unwrap();
        let engine = Engine::new(Limits::default()).unwrap();
        let Err(error) = engine.interpreter(&module) else {
            panic!("mismatched schema accepted")
        };
        assert!(
            error
                .message
                .contains(&format!("{namespace}::sync is not allowed"))
        );
    }

    #[test]
    fn previous_private_protocol_engines_are_refused_before_use() {
        let engine = Engine::new(Limits::default()).unwrap();
        let legacy = wat::parse_str(r#"(module (import "tembra-interpreter-v1" "sync" (func (param i32 i32) (result i32))))"#).unwrap();
        let Err(error) = engine.clone().interpreter(&legacy) else {
            panic!("old protocol accepted")
        };
        assert!(
            error
                .message
                .contains("tembra-interpreter-v1::sync is not allowed")
        );
        // The v12 interpreter selects methods by name; an identical WASI schema does not admit it.
        let previous = crate::abi::IMPORT_MODULE.replacen("-v13-", "-v12-", 1);
        assert_ne!(previous, crate::abi::IMPORT_MODULE);
        let module = wat::parse_str(format!(
            "(module (import {previous:?} \"sync\" (func (param i32 i32) (result i32))))"
        ))
        .unwrap();
        let Err(error) = engine.interpreter(&module) else {
            panic!("v12 protocol accepted")
        };
        assert!(
            error
                .message
                .contains(&format!("{previous}::sync is not allowed"))
        );
    }
}
