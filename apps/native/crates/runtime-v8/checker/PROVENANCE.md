# Embedded TypeScript checker

The native JS packages pin `typescript@5.9.3`. Install one with
`(cd apps/native/js/v4 && bun install --frozen-lockfile)` before building
the runtime on its own. The build reads the first installed package in
`v4`, `compat`, `remote-dom` order. It performs no network access.

`build.rs` copies the unmodified `lib/typescript.js` and assembles the
ES2022 declarations in Cargo's output directory. It follows every lib
reference from `lib.es2022.d.ts`, orders the files by name, and removes
reference directives because the checker uses `noLib`. Both outputs must
match the SHA-256 digests in the build script. They are embedded in the
binary. The TypeScript Apache 2.0 license is in `LICENSE.txt`.

`host.js` runs the checker in strict mode over the library, the current
`pm` declarations and one agent script inside V8.
