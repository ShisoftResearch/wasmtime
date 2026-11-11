# Actual extern leaf behind Any

Parent authorizes the already-modeled unsupported-root guard when the actual value is an extern leaf behind an Any-typed persistent global/table. RootClass and Kind classify the stored value, not the declared heap-top. An actual object root remains Kind=object; an actual extern bridge with no ObjectId remains Kind=plain. No scalar/function broadening. Apply before effects using both addressing policy decoders, and keep volatile/nonpersistent positives. This is a source classification refinement of the 16-case root capability model, not a new wire encoding.
