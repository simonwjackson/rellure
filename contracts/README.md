# Contracts

The Rust service owns the application protocol in
`services/comics/src/rpc/contract.rs`. `generated/comics.ts` and
`generated/comics.schema.json` are build artifacts and must not be edited by
hand.

Regenerate both artifacts from the repository development shell:

```sh
services/comics/generate-contracts.sh
```

Verify that checked-in artifacts match Rust without changing them:

```sh
services/comics/generate-contracts.sh --check
```

The TypeScript file provides compile-time request/response unions. The JSON
Schema is the runtime trust-boundary contract used to reject malformed or
unknown network responses. Ordinary shell, asset, WASM, and comic-page bytes
remain HTTP resources outside this RPC contract.
