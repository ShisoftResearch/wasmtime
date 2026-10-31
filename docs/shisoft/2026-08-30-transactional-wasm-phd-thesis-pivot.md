# Transactional WebAssembly PhD Thesis Pivot

Date: 2026-08-30

Status: Draft for discussion with the advisor

## Purpose

This note records a possible pivot from treating the construction of a
configurable persistent transactional WebAssembly runtime as the dissertation's
main contribution. The implementation remains valuable, but it should become
the experimental and validation platform for a broader research claim.

The motivation is not simply that coding agents reduce implementation effort.
A PhD contribution should not depend on how much code was difficult to write.
It should establish new and generalizable knowledge: a semantic model, a
correctness criterion, a theorem, a new abstraction or mechanism, or a
non-obvious empirical result.

## Diagnosis Of The Current Thesis Direction

The current system already has much of the structure needed to select among
implementations:

- concurrency control is selected at compile time from seven policies;
- MVCC is a separate compile-time dimension;
- `VMemory`, file-backed storage, and DAX PMEM are represented as transactional
  memory backends;
- the runtime has an object-index persistence policy boundary, although the
  persistent-index alternative is not implemented;
- the benchmark already compares fourteen concurrency-control/MVCC builds and
  multiple backends.

The relevant implementation boundaries are in
`crates/wasmtime/src/runtime/transaction/config.rs`, and the existing benchmark
matrix is documented in `docs/shisoft/2026-07-31-transaction-cc-benchmark.md`.

A thesis whose central result is only the following would be weak:

> One source tree can compile several specialized configurations with
> acceptable abstraction overhead.

With compile-time feature selection and monomorphization, negligible or zero
steady-state dispatch overhead is a plausible and largely expected outcome.
Showing that outcome is useful implementation validation, but it does not by
itself answer a surprising research question.

The distinction is:

- **Engineering result:** several configurations can be built and have low
  abstraction overhead.
- **Research result:** the work defines what every configuration must mean,
  discovers non-obvious interactions among configuration axes, or develops a
  principled way to verify or select configurations.

The configurable implementation should therefore be retained as enabling
infrastructure rather than discarded.

## Recommended Thesis Direction

A possible title is:

> **Portable Durable Transactions for WebAssembly: Semantics, Verification,
> and Specialization**

A candidate central claim is:

> Durable transactions can be exposed as a first-class WebAssembly abstraction
> with configuration-independent observable semantics, even when
> implementations use different concurrency controls, persistence backends,
> and object representations.

This claim moves the thesis one level above implementation. The Wasmtime system
becomes evidence that the abstraction can be implemented, verified, and
specialized efficiently.

## Research Question 1: Semantics Of Durable WebAssembly Transactions

The first question is:

> What observable behavior should persistent transactional WebAssembly provide
> in the presence of concurrency, aborts, traps, crashes, and recovery?

The semantic model should eventually cover:

- `tfunc`, `tcall`, `ttry`, `tfail`, commit, and abort;
- transaction boundaries and nested transactional calls;
- traps, host panics, cancellation, and process or machine crashes;
- volatile state versus durable state;
- transactional memories, globals, tables, roots, and persistent WasmGC
  objects;
- object promotion, stable identity, version selection, and persistent GC;
- recovery and the visibility of committed and uncommitted observations.

Persistent software transactional memory research already defines durable
opacity, so the thesis should build on that foundation rather than claim the
general concept as new. The possible novelty is a Wasm-specific correctness
criterion that incorporates typed instructions, structured control, traps,
host calls, persistent object graphs, and portable engine behavior.

Possible outputs include:

- an operational semantics for persistent transactional Wasm;
- a definition such as *Wasm durable opacity*;
- an executable reference interpreter or state machine;
- a mechanized proof for a core fragment;
- litmus tests generated from the model;
- differential tests against Wizard and Wasmtime;
- identified ambiguities or inconsistencies in the current transaction
  proposal.

Formal treatment is a natural fit for WebAssembly. Wasm already has a history
of mechanized semantics, and the evolving specification process expects formal
rules, prose, a reference implementation, and tests.

## Research Question 2: Transactions And Host Effects

The second question is:

> How can a WebAssembly transaction remain meaningful when it invokes effects
> that the runtime cannot roll back?

A transaction can restore its own memory but cannot automatically reverse:

- file writes;
- network sends;
- clock or randomness observations;
- mutations of host-owned resources;
- calls into independently implemented components;
- asynchronous work that outlives the transaction.

One possible contribution is a transaction-effect discipline for imported
functions and component boundaries. Effects could be classified as:

- `pure`: safe to execute and repeat;
- `transactional`: enrolled in the same transaction;
- `deferred`: executed only after commit;
- `compensatable`: executed immediately with a defined inverse operation;
- `irrevocable`: rejected inside a transaction or treated as an explicit commit
  boundary.

The research questions include which combinations preserve atomicity, how
effects compose across component boundaries, and what happens under traps,
cancellation, or crashes. The contribution could include a type-and-effect
system, static validation rules, runtime protocols, a soundness result, and a
Wasmtime implementation.

This direction is specifically relevant to WebAssembly because the runtime is
an embedding boundary. The Component Model's typed asynchronous effects and
explicit host/component task boundaries provide a useful comparison and a
possible integration point.

## Research Question 3: Configuration-Independent Correctness

The third question is:

> What obligations are sufficient for different transaction implementations
> to refine the same language-level semantics?

The intended structure is:

```text
transactional WebAssembly semantics
                |
                v
abstract durable transaction machine
                |
                v
implementation and refinement obligations
                |
                v
concurrency control x backend x object representation
```

Each implementation may need to establish properties such as:

- atomic visibility;
- isolation or opacity;
- failure atomicity;
- one unambiguous durable commit point;
- idempotent recovery;
- stable persistent object identity;
- correct root and object-graph recovery;
- correct treatment of aborted, obsolete, and concurrent versions;
- preservation of transaction behavior across backend restart.

A full proof of production Wasmtime is not required as the first step. A
practical verification stack could combine:

- a small executable reference model;
- exhaustive exploration of bounded schedules;
- enumeration of persistence crash cutpoints;
- property-based history generation and shrinking;
- differential tests across every compiled configuration;
- a formal proof for the abstract protocol;
- refinement testing for the production runtime.

The generalizable result would be a set of implementation obligations that are
sufficient for interchangeable transaction backends to preserve the language
semantics.

## Research Question 4: Workload-Directed Specialization

Performance can remain part of the dissertation, but the question should be
changed from:

> Does configurable implementation add acceptable overhead?

to:

> How do transaction implementation choices interact, and can a compiler or
> configuration tool select a near-optimal specialization for a workload and
> storage platform?

Relevant interactions include:

- backend persistence latency versus lock-holding time;
- concurrency control versus abort and retry cost;
- MVCC versus durable write amplification and version reclamation;
- object addressing versus lookup cost, movement, and compaction;
- stable `ObjectId` identity versus direct or relative persistent addressing;
- object-index reconstruction versus persisted-index recovery cost;
- read/write-set shape versus undo, redo, and copy-on-write publication;
- runtime generality versus compile-time elimination of unused machinery.

Possible contributions include:

- a factorial study that quantifies interaction effects rather than only main
  effects;
- interpretable rules explaining when each design is appropriate;
- a workload profiler and offline configuration selector;
- a compiler that emits a specialized runtime;
- evidence that the selected configuration performs close to an exhaustive
  oracle while preserving the common semantics.

The selector is optional. Clear and general design principles may be more
valuable than an opaque learning model.

## Recommended Three-Paper Thesis Structure

The four research questions can be organized into three publishable units.

### Paper 1: Semantics And Correctness

- Define persistent transactional WebAssembly.
- Define the correctness condition.
- Provide an executable or mechanized model.
- Derive litmus tests and compare them with the proposal and implementations.

### Paper 2: Transactional Effects And Persistent Objects

- Define safe interaction with host and component effects.
- Cover persistent WasmGC identity, promotion, roots, and recovery.
- Provide static or dynamic enforcement and a soundness argument.

### Paper 3: Verified Refinement And Specialization

- Express the obligations of concurrency-control, storage, and addressing
  implementations.
- Validate several configurations against the same model.
- Study cross-layer interactions and workload-directed specialization.

The current Wasmtime implementation supports all three papers: it is the
real-system validation target rather than the sole claimed contribution.

## Alternative Thesis Emphases

### Systems-First

Focus on cross-layer interactions, crash injection, workload characterization,
and specialization. Formal work is limited to an executable reference model
and explicit correctness contracts.

Advantages:

- makes maximum use of the existing implementation and benchmark platform;
- produces concrete experimental results quickly;
- fits systems venues and systems-oriented advising.

Risks:

- a benchmark matrix alone is not a thesis;
- an automatic selector can become a shallow machine-learning exercise unless
  it produces generalizable insights;
- realistic workloads and hardware coverage are expensive.

### Programming-Languages/Formal-Methods-First

Focus on operational semantics, durable opacity, effect typing, and mechanized
refinement.

Advantages:

- provides a clear intellectual contribution independent of implementation
  volume;
- matches WebAssembly's formal specification culture;
- can expose bugs and ambiguities that ordinary testing misses.

Risks:

- proof engineering can consume the dissertation if scoped too broadly;
- a formal-methods collaborator or co-advisor may be needed;
- the first model must deliberately omit large parts of Wasm.

### Hybrid: Recommended

Define a small formal or executable semantic core, use it to derive concrete
runtime obligations and tests, then evaluate specialization in the real
Wasmtime implementation.

This approach preserves the systems work while making the central contribution
about semantics, correctness, and general design principles.

## Ninety-Day Pivot Plan

The pivot should begin with a bounded feasibility study rather than an
immediate commitment to a multi-year formalization.

### Weeks 1-3: Thesis Prospectus And Literature Map

Write a two-page prospectus containing:

- one central thesis claim;
- three research questions;
- the precise gap in prior work;
- the role of the existing implementation;
- falsifiable success criteria;
- likely publication units.

Build a literature map covering:

- WebAssembly semantics and mechanization;
- persistent STM, durable opacity, and durable linearizability;
- crash-consistency verification;
- effect systems and transactional effects;
- persistent object identity and GC;
- persistent-memory transaction design tradeoffs.

### Weeks 4-6: Minimal Executable Semantics

Model only:

- one transactional memory;
- two concurrent transactions;
- read, write, commit, and abort;
- trap and crash events;
- restart and recovery.

Create ten to twenty litmus tests and compare the expected histories with the
current runtime. Do not initially model the whole proposal, WasmGC, every
concurrency-control policy, or every backend.

### Weeks 7-9: Add One Wasm-Specific Difficulty

Add exactly one of:

- persistent object references and stable identity; or
- a host effect that cannot be rolled back.

Try to produce a counterexample demonstrating that an informal rule is
ambiguous, insufficient, or violated by an implementation. A concrete
counterexample would strongly justify the pivot.

### Weeks 10-12: Advisor Decision Gate

Present:

- evidence that compile-time configurability has predictably negligible
  dispatch overhead;
- the proposed language-level correctness model;
- any counterexample, ambiguity, or missing semantic rule discovered;
- three scoped research questions and their evaluation plans;
- a clear statement that the runtime remains the experimental platform.

Proceed only after deciding whether the dissertation will be systems-first,
formal-methods-first, or hybrid.

## Advisor-Facing Proposal

A concise way to present the pivot is:

> The configurable runtime remains valuable, but compile-time specialization
> makes low dispatch overhead an expected engineering property rather than a
> sufficient dissertation contribution. I propose treating the runtime as an
> experimental platform and changing the central contribution to
> configuration-independent semantics and correctness for persistent
> transactional WebAssembly. The dissertation would define the semantics,
> establish implementation obligations across concurrency-control, backend,
> and object-representation choices, and then evaluate workload-directed
> specialization without changing observable behavior.

Questions for the advisor:

1. Is low-overhead configurability intended as the main dissertation claim or
   as enabling infrastructure?
2. Would a semantics-and-correctness pivot fit the committee and expected
   venues?
3. Should host/component effects or persistent object semantics be the first
   Wasm-specific research problem?
4. Is a formal-methods collaborator or co-advisor available if mechanization
   becomes central?

## Decision Criteria

Continue with the hybrid pivot if:

- the semantic gap is real and can be stated precisely;
- the work can produce counterexamples, theorems, or reusable correctness
  obligations;
- the current implementation can validate the model without being rewritten;
- each planned paper has an independent research question;
- the scope can be reduced to a formal core rather than all of Wasm.

Prefer a systems-first pivot if:

- formal collaboration is unavailable;
- workload/backend interactions produce large and explainable effects;
- realistic applications and hardware are available;
- the work yields general design principles rather than only benchmark tables.

Consider a more substantial topic change if:

- the expected contribution remains only implementing options and measuring
  abstraction overhead;
- no semantic, correctness, or cross-layer question can be made central;
- the advisor does not support the revised research questions;
- completing the configuration matrix would consume the remaining PhD without
  producing independent publishable claims.

## Initial References

- Conrad Watt. *Mechanising and Verifying the WebAssembly Specification*.
  CPP 2018.
  <https://www.cl.cam.ac.uk/~caw77/papers/mechanising-and-verifying-the-webassembly-specification.pdf>
- Andreas Rossberg et al. *Wasm SpecTec: Engineering a Formal Language
  Standard*. 2024. <https://arxiv.org/abs/2311.07223>
- Eleni Bila et al. *Defining and Verifying Durable Opacity: Correctness for
  Persistent Software Transactional Memory*. 2020.
  <https://arxiv.org/abs/2004.08200>
- Virendra Marathe et al. *Persistent Memory Transactions*. 2018.
  <https://arxiv.org/abs/1804.00701>
- WebAssembly Component Model. *Concurrency Design*.
  <https://github.com/WebAssembly/component-model/blob/main/design/mvp/Concurrency.md>

## Next Decision

Choose the intended research identity before expanding implementation scope:

- systems experimentation;
- programming languages and formal methods; or
- a hybrid semantics-and-systems thesis.

The hybrid direction is the current recommendation.
