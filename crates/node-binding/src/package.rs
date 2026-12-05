//! Surface the native Orb package reader to the SDK's source bundler.
use crate::NodeContract;
use napi::bindgen_prelude::{Buffer, Uint8Array};
use napi_derive::napi;

/// A checked distribution package shared with the Rust facade.
#[napi]
pub struct OrbPackage {
    package: tembra_executor_wasm::OrbPackage,
}

#[napi]
impl OrbPackage {
    /// Parse ZIP bytes without starting a guest.
    #[napi(constructor)]
    pub fn new(bytes: Uint8Array) -> napi::Result<Self> {
        Ok(Self {
            package: tembra_executor_wasm::OrbPackage::decode(&bytes)
                .map_err(|error| napi::Error::from_reason(error.to_string()))?,
        })
    }

    /// Bound reads before the complete ZIP is available.
    #[napi]
    pub fn archive_limit() -> u32 {
        tembra_executor_wasm::OrbPackage::MAX_ARCHIVE_BYTES as u32
    }

    /// Return the checked version and registration metadata.
    #[napi]
    pub fn manifest(&self) -> napi::Result<String> {
        serde_json::to_string(self.package.manifest())
            .map_err(|error| napi::Error::from_reason(error.to_string()))
    }

    /// Resolve a candidate module name without copying its contents.
    #[napi]
    pub fn has_file(&self, name: String) -> bool {
        self.package.file(&name).is_some()
    }

    /// Copy an archive member for the SDK's package-local bundler.
    #[napi]
    pub fn file(&self, name: String) -> Option<Buffer> {
        self.package.file(&name).map(|file| file.to_vec().into())
    }

    /// Use the same WIT resolution as the native facade.
    #[napi]
    pub fn contract(&self) -> napi::Result<NodeContract> {
        self.package
            .contract()
            .map(|contract| NodeContract { contract })
            .map_err(|error| napi::Error::from_reason(error.to_string()))
    }

    /// Return a checked artifact for a component or an already bundled source Orb.
    #[napi]
    pub fn artifact(&self) -> napi::Result<Buffer> {
        self.package
            .artifact()
            .map(Into::into)
            .map_err(|error| napi::Error::from_reason(error.to_string()))
    }
}
