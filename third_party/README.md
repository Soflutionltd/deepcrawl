# third_party

The source of the Moli browser engine and of the repositories it is built from, copied here so
that deepcrawl builds without any of them being reachable. Nothing in this folder was written
for deepcrawl: each folder is the content of the repository at the commit below, without its
Git history, and with the few changes listed under "What differs from the original".

`Cargo.toml` at the root points at these folders: the `moli` dependency, and the `[patch]`
tables that replace the crates Moli builds against modified copies of.

| Folder | Copied from | Commit | Crates used | License |
| --- | --- | --- | --- | --- |
| `anyrender` | https://github.com/ldm0/anyrender | `3ff99c18f3806c0064201f10a9cbc15336cfd005` | 3 | MIT OR Apache-2.0 |
| `blitz` | https://github.com/DioxusLabs/blitz | `fb8d6c15e9ce062b3b41e71cd48988f0093506cc` | 1 | MIT OR Apache-2.0 OR MPL-2.0 |
| `cookie-rs` | https://github.com/ldm0/cookie-rs | `434e80cfcf2e99f92b1e7c8988a7add714c6ea96` | 1 | MIT OR Apache-2.0 |
| `curl-rust` | https://github.com/lexmount/curl-rust | `0392e12475d8d1160d4cae07c172cac02797cc25` | 2 | MIT |
| `html5ever` | https://github.com/lexmount/html5ever | `4574311c63e79bba7d4ddb98cb0562d8dad499ee` | 1 | MIT OR Apache-2.0 |
| `krilla` | https://github.com/lexmount/krilla | `c1f42beeb7fcefd958c27e3a72c5f120eba071b7` | 1 | MIT OR Apache-2.0 |
| `libjpeg-turbo-rs` | https://github.com/lexmount/libjpeg-turbo-rs | `82a1375407abda75ffc31ee0dad5920bc219d84e` | 1 | MIT OR Apache-2.0 |
| `moli` | https://github.com/lexmount/moli | `95948200df1bfa269c2f60a7c570bef1b8b247ab` | 101 | (MIT OR Apache-2.0) AND BSD-3-Clause, (MIT OR Apache-2.0) AND MPL-2.0, MIT, MIT OR Apache-2.0, MPL-2.0, see the license files of the folder |
| `parley` | https://github.com/lexmount/parley | `b456e278105eccf378fdbdb5cd1bcbffdc430c58` | 6 | Apache-2.0 OR MIT, MIT |
| `pdf-writer` | https://github.com/typst/pdf-writer | `fdf090125f1e7209fa630c4ca1f5f29910c87c93` | 1 | MIT OR Apache-2.0 |
| `resvg` | https://github.com/lexmount/resvg | `a137793a5749c27862b724eef60c4734526b14a0` | 1 | Apache-2.0 OR MIT |
| `rust-openssl` | https://github.com/lexmount/rust-openssl | `4497b245b09660f838dd00750616929b4cfe52ba` | 1 | MIT |
| `rust-url` | https://github.com/lexmount/rust-url | `ca9fcad2b99f20c30c28a618ad78410f6fd31161` | 4 | MIT OR Apache-2.0 |
| `stylo` | https://github.com/lexmount/stylo | `3a089a7b24ee4135660d69c91dc08b8c95ad8d68` | 11 | MIT OR Apache-2.0, MPL-2.0 |
| `subsetter` | https://github.com/lexmount/subsetter | `8d3815245835af309559c3b4a872d6a0a54913a9` | 1 | MIT OR Apache-2.0 |
| `svgtypes` | https://github.com/lexmount/svgtypes | `520374d714d69f8e2dc93c81a9d6be559ecde3ff` | 1 | Apache-2.0 OR MIT |
| `taffy` | https://github.com/ldm0/taffy | `0a337871fa44db7d48571b06668f92737eefa8c2` | 1 | MIT |
| `v_escape` | https://github.com/lexmount/v_escape | `d30e780f4d498ffae80e836bc046501f6dfde47a` | 2 | MIT OR Apache-2.0 |
| `vello` | https://github.com/ldm0/vello | `1f3376b102ca9a0950221f3df09316c4ef1299ba` | 2 | Apache-2.0 OR MIT |
| `wasm_dep_analyzer` | https://github.com/ldm0/wasm_dep_analyzer | `17df042b381db26705b13353a3daf52cbbd56ab1` | 1 | MIT |

Left out of the copy, because the build does not read them: the `references`, `tests` and
`fuzz` folders of `libjpeg-turbo-rs` (528 MB of reference images and test data), and the 538
test snapshots of `vello` with its `.gitattributes`, which that repository keeps in Git LFS.

Each folder keeps the license files of its repository. `curl-rust/curl-sys/curl` is the source
of curl itself, under the curl license (`COPYING` in that folder).

## What differs from the original

Cargo hides the warnings of a crate it downloads and shows those of a crate it reads from a
folder. The copies gave 36 of them, corrected here without changing what the code does:

- `wasm_dep_analyzer/src/lib.rs` and `cookie-rs/src/jar.rs`: `'_` written out on 28 return types.
- `cookie-rs/src/parse.rs`: `i64::MAX` instead of `i64::max_value()`, and `parse_date` parses
  through `time::parsing::Parsed::parse_items`, the public way, instead of a method of `time`
  that is deprecated and due to be removed. A date followed by other characters is still refused.
- `cookie-rs/Cargo.toml`: declares the `nightly` configuration name its code tests for.
- `krilla/crates/krilla/src/interactive/annotation.rs`: an import that made `f32::INFINITY`
  name a deprecated constant is removed.
- `rust-openssl/openssl-sys/src/lib.rs`: a `#[path]` attribute without effect is removed.

One dependency is newer than the one Moli v1.1.28 asks for: `rusqlite` 0.43.0 instead of 0.40.2,
in the six `Cargo.toml` of Moli that name it. It brings `libsqlite3-sys` 0.40.0, whose SQLite
no longer has the flaw of RUSTSEC-2026-0459 (fixed from 0.39.0).

## What is still downloaded when building

The V8 JavaScript engine is not built from source: the build script of the `v8` crate
(`moli/vendor/v8-152.2.0/build.rs`) downloads a prebuilt static library from the releases of
https://github.com/denoland/rusty_v8. `RUSTY_V8_MIRROR` names another place to take it from.
Every other crate comes from crates.io, at the versions `Cargo.lock` records.

## Updating

To move to another release of Moli, replace each folder with the content of its repository at
the commit the `Cargo.toml` of that release names, update the table above, then run
`cargo test --locked` after `cargo update -p moli`.
