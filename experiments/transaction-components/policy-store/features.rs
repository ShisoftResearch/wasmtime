//! Reject incomplete or ambiguous specialized compositions at compile time.

macro_rules! require_policy {
    ($message:literal, $($feature:literal),+ $(,)?) => {
        #[cfg(not(any($(feature = $feature),+)))]
        compile_error!($message);
    };
}

macro_rules! exclusive_pair {
    ($a:literal, $b:literal) => {
        #[cfg(all(not(feature = "comparison"), feature = $a, feature = $b))]
        compile_error!(concat!(
            "select one policy per component, or enable comparison: ",
            $a,
            " + ",
            $b
        ));
    };
}

require_policy!(
    "select a logging policy",
    "logging-zero",
    "logging-redo",
    "logging-undo"
);
require_policy!(
    "select an object-finding policy",
    "object-table-indexed",
    "object-table-scan"
);
#[cfg(feature = "probe-policies")]
require_policy!(
    "select a naming policy",
    "naming-monotonic",
    "naming-qualified"
);
#[cfg(feature = "probe-policies")]
require_policy!(
    "select a resolver probe policy",
    "resolver-sparse",
    "resolver-dense"
);
#[cfg(feature = "probe-policies")]
require_policy!(
    "select an encoding probe policy",
    "encoding-whole",
    "encoding-delta"
);

exclusive_pair!("logging-zero", "logging-redo");
exclusive_pair!("logging-zero", "logging-undo");
exclusive_pair!("logging-redo", "logging-undo");
exclusive_pair!("object-table-indexed", "object-table-scan");
exclusive_pair!("naming-monotonic", "naming-qualified");
exclusive_pair!("resolver-sparse", "resolver-dense");
exclusive_pair!("encoding-whole", "encoding-delta");

#[cfg(all(
    not(feature = "probe-policies"),
    any(
        feature = "naming-monotonic",
        feature = "naming-qualified",
        feature = "resolver-sparse",
        feature = "resolver-dense",
        feature = "encoding-whole",
        feature = "encoding-delta"
    )
))]
compile_error!(
    "auxiliary policy features require probe-policies; they select model probes, not the file-store format"
);
