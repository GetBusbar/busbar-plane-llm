//! The codec hosts the integration suites hand the exchange and the codecs.

/// The OS CSPRNG and the system clock in whole seconds, read the way the kernel's host reads them.
pub struct TestHost;

impl crate::codec::cells::CodecHost for TestHost {
    fn fill_entropy(&self, out: &mut [u8]) -> bool {
        getrandom::fill(out).is_ok()
    }

    fn wall_clock_now(&self) -> Option<u64> {
        Some(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs()),
        )
    }
}

/// Constant entropy (a minted id renders the same twice) and no clock.
pub struct SevensHost;

impl crate::codec::cells::CodecHost for SevensHost {
    fn fill_entropy(&self, out: &mut [u8]) -> bool {
        out.fill(7);
        true
    }

    fn wall_clock_now(&self) -> Option<u64> {
        None
    }
}

/// THE FAR-END FAULT READING the reply engine's fault carries (1.5.5's breaker reading, which the deleted
/// door handed the kernel's breaker): what the reply judged about the far end, apart from the walk's
/// verdict. Under MIN-3 the plane states it to core as ATTEMPT ([`crate::plane::attempt_of`]); these
/// constants keep the reply engine's own classification under test.
pub mod breaker {
    use crate::exchange::reply::Fault;
    use busbar_plugin_sdk::upstream::{Disposition, StatusClass};

    /// No fault of the far end.
    pub const FAULT_NONE: u8 = 0;
    /// A transient fault: another attempt may succeed.
    pub const FAULT_TRANSIENT: u8 = 1;
    /// The far end is down for this credential or account.
    pub const FAULT_HARD: u8 = 2;
    /// The far end throttled the request.
    pub const FAULT_RATE_LIMIT: u8 = 3;
    /// The caller's own fault.
    pub const FAULT_CALLER: u8 = 4;

    /// The reading of `fault`.
    #[must_use]
    pub fn breaker_fault(fault: Option<&Fault>) -> u8 {
        match fault {
            None => FAULT_NONE,
            Some(Fault::Transient(_)) => FAULT_TRANSIENT,
            Some(Fault::Judged {
                disposition: Disposition::TransientUpstream,
                class: Some(StatusClass::RateLimit),
            }) => FAULT_RATE_LIMIT,
            Some(Fault::Judged { disposition, .. }) => match disposition {
                Disposition::ClientFault => FAULT_CALLER,
                Disposition::TransientUpstream => FAULT_TRANSIENT,
                Disposition::HardDown => FAULT_HARD,
                Disposition::ContextLength => FAULT_NONE,
            },
        }
    }
}

/// The JSON trees the suites build and read: the plane's seam (the engine's facade), so a test names
/// no other library. The dialect traits and the IR still hold `serde_json` trees until the shared
/// types move to the facade; a test crosses to them through [`shared`] and back through [`own`].
/// Both bridges, and nothing else here that names `serde_json`, go with that move.
pub mod tree {
    pub use crate::codec::json::{Map, Value};
    /// The member of `value` at the JSON pointer `path`, as serde_json's `Value::pointer` reads it.
    pub use busbar_plugin_sdk::json::pointer as at;
    pub use busbar_plugin_sdk::json::{
        json, JsonContainerTrait, JsonValueMutTrait, JsonValueTrait,
    };

    /// The shared (`serde_json`) form of a facade tree: what a dialect trait method takes.
    ///
    /// # Panics
    /// When `value` nests beyond the document bound.
    #[must_use]
    pub fn shared(value: &Value) -> serde_json::Value {
        crate::codec::json::legacy::from_contract(value).expect("a tree within the bound")
    }

    /// The facade tree of a shared (`serde_json`) value: what a dialect trait method returned.
    ///
    /// # Panics
    /// When `value` nests beyond the document bound.
    #[must_use]
    pub fn own(value: &serde_json::Value) -> Value {
        read(&crate::codec::json::legacy::to_vec(value).expect("a tree within the bound"))
    }

    /// Read one document the way a typed field reads it, through the engine's reader: a number is a `u64`, an
    /// `i64` or an `f64`, so a read tree compares by meaning with a built one (`json!(0.2)`). A suite that
    /// pins a number's lexeme reads through [`crate::codec::json::parse`] instead.
    ///
    /// # Panics
    /// When `bytes` is not one JSON document.
    #[must_use]
    pub fn read(bytes: impl AsRef<[u8]>) -> Value {
        busbar_plugin_sdk::json::parse_typed(bytes.as_ref())
            .expect("the bytes are one JSON document")
    }

    /// Read one document keeping every number's lexeme as written (`1e2`, `0.0000001`, a 19-digit integer), through the
    /// plane's seam. For a suite whose subject is the number's exact text.
    ///
    /// # Panics
    /// When `text` is not one JSON document.
    #[must_use]
    pub fn read_exact_str(text: &str) -> Value {
        crate::codec::json::parse::<Value>(text.as_bytes()).expect("the text is one JSON document")
    }

    /// [`read`], or `None` when the bytes are not one JSON document.
    #[must_use]
    pub fn try_read(bytes: impl AsRef<[u8]>) -> Option<Value> {
        busbar_plugin_sdk::json::parse_typed(bytes.as_ref()).ok()
    }

    /// Read one document from text through the plane's seam.
    ///
    /// # Panics
    /// When `text` is not one JSON document.
    #[must_use]
    pub fn read_str(text: &str) -> Value {
        read(text.as_bytes())
    }

    /// Read one document into a typed value (a derived `Deserialize`), through the engine's reader.
    ///
    /// # Panics
    /// When `bytes` is not one such document.
    #[must_use]
    pub fn read_as<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> T {
        busbar_plugin_sdk::json::parse(bytes).expect("the bytes are one such document")
    }

    /// The text of `value`, through the plane's seam.
    ///
    /// # Panics
    /// When `value` cannot be written.
    #[must_use]
    pub fn text<T: serde::Serialize + ?Sized>(value: &T) -> String {
        crate::codec::json::to_string(value).expect("the value is written")
    }

    /// A tree of either kind (a shared `serde_json` value a dialect returned, or a facade tree), as the facade's,
    /// so a suite compares what a dialect returned with what it built by meaning without a bridge at every line.
    pub trait ToTree {
        /// The facade tree.
        fn to_tree(&self) -> Value;
    }

    impl ToTree for Value {
        fn to_tree(&self) -> Value {
            self.clone()
        }
    }

    impl ToTree for serde_json::Value {
        fn to_tree(&self) -> Value {
            own(self)
        }
    }

    impl<T: ToTree + ?Sized> ToTree for &T {
        fn to_tree(&self) -> Value {
            (**self).to_tree()
        }
    }

    /// [`ToTree::to_tree`] of `value`.
    #[must_use]
    pub fn any(value: &(impl ToTree + ?Sized)) -> Value {
        value.to_tree()
    }

    /// The pretty-printed bytes of `value`, through the engine's writer.
    ///
    /// # Panics
    /// When `value` cannot be written.
    #[must_use]
    pub fn bytes_pretty<T: serde::Serialize + ?Sized>(value: &T) -> Vec<u8> {
        busbar_plugin_sdk::json::to_vec_pretty(value).expect("the value is written")
    }

    /// The bytes of a shared (`serde_json`) tree, written as the shared types write it today (every number
    /// lexeme as held). Goes with the shared types.
    ///
    /// # Panics
    /// When `value` cannot be written.
    #[must_use]
    pub fn shared_bytes(value: &serde_json::Value) -> Vec<u8> {
        crate::codec::json::legacy::to_vec(value).expect("the value is written")
    }

    /// The bytes of `value`, through the plane's seam.
    ///
    /// # Panics
    /// When `value` cannot be written.
    #[must_use]
    pub fn bytes<T: serde::Serialize + ?Sized>(value: &T) -> Vec<u8> {
        crate::codec::json::to_vec(value).expect("the value is written")
    }
}
