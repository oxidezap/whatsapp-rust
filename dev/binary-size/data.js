window.BENCHMARK_DATA = {
  "lastUpdate": 1797119565263,
  "repoUrl": "https://github.com/oxidezap/whatsapp-rust",
  "entries": {
    "whatsapp-rust binary size": [
      {
        "commit": {
          "author": {
            "email": "117304815+codspeed[bot]@users.noreply.github.com",
            "name": "codspeed[bot]",
            "username": "codspeed[bot]"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "6b4b9e6e23fa3a92180406ebad876067d398f86c",
          "message": "bench(signal): presize the session table in cold_session_cache_churn (#2078)\n\nCo-authored-by: codspeed[bot] <117304815+codspeed[bot]@users.noreply.github.com>",
          "timestamp": "2026-11-21T23:27:17-03:00",
          "tree_id": "7e2cd37ccfc65baeff76a5a8e3c0f7dfeb24e1f9",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/6b4b9e6e23fa3a92180406ebad876067d398f86c"
        },
        "date": 1795315672066,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12629416,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10242296,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12627371,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2699355,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 859399,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 233899,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 85272,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26101,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1897633,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 653398,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 69444,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12780,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1237466,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2301001,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 755313,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24456,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1280195,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41646,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "69648090d9a538af317acf96f583d43c3576570f",
          "message": "fix(usync): isolate unavailable group account anchors (#2077)",
          "timestamp": "2026-11-21T23:27:34-03:00",
          "tree_id": "be7cc02ab565f18e5e93621f8e308795e6d24ce0",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/69648090d9a538af317acf96f583d43c3576570f"
        },
        "date": 1795315694588,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12637096,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10248824,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12636423,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2703919,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 859399,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 233899,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 85272,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26101,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1897633,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 653398,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 69444,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12780,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1238377,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2301930,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 755313,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24456,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1283988,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41814,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "718306460c7ea18b6a90ead7b3e504befc60dce3",
          "message": "perf(store): reclaim sparse payload for consumed prekey runs (#2080)",
          "timestamp": "2026-11-22T02:12:23-03:00",
          "tree_id": "beb191de788a2b89983783c445cc673a824e8cf1",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/718306460c7ea18b6a90ead7b3e504befc60dce3"
        },
        "date": 1795325071196,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12637096,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10248824,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12636423,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2703919,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 859399,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 233899,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 85272,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26101,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1897633,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 653398,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 69444,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12780,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1238377,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2301930,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 755658,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24464,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1283988,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41814,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "7529c14d37d9b68bd4c96ffa4602160ed8d1363b",
          "message": "perf(client): outline durability probe and deduplicate builder monomorphizations (#2081)",
          "timestamp": "2026-11-22T03:17:52-03:00",
          "tree_id": "5dce757a77e6aa8a3ce2380423a959670e019674",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/7529c14d37d9b68bd4c96ffa4602160ed8d1363b"
        },
        "date": 1795329153511,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12636968,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10248504,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12636415,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2703448,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 859399,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 233899,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 85272,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26101,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1897633,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 653398,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 69444,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12780,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1238486,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2301930,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 755658,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24464,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1283989,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41814,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "77344604ab346a6ee162865d5fe72f5975e64a6d",
          "message": "perf(send): avoid heap allocation on fast pre-wire flush confirmation (#2082)",
          "timestamp": "2026-11-22T08:18:17-03:00",
          "tree_id": "4d9971fe05bfaac35ac5940f086992cef8bdede2",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/77344604ab346a6ee162865d5fe72f5975e64a6d"
        },
        "date": 1795346939529,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12637096,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10248632,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12636375,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2703490,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 859399,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 233899,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 85272,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26101,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1897633,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 653398,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 69444,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12780,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1238612,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2301930,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 755658,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24464,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1283989,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41814,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "918e3823fa292d016198117b1377cb38d402d3bf",
          "message": "perf(store): inline msg_id strings in memory backend keys (#2084)",
          "timestamp": "2026-11-22T08:19:26-03:00",
          "tree_id": "e8d363fdffe6bc85ff7ae6bce8b3d5afcb185028",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/918e3823fa292d016198117b1377cb38d402d3bf"
        },
        "date": 1795347323518,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12637096,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10248632,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12636375,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2703490,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 859399,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 233899,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 85272,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26101,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1897633,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 653398,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 69444,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12780,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1238612,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2301930,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 755739,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24468,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1283989,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41814,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "dec07056d3e9524441ceba53b478f78265421699",
          "message": "perf(cache): memoize contact notification hashes on CachedMapping (#2085)\n\nCo-authored-by: autofix-ci[bot] <114827586+autofix-ci[bot]@users.noreply.github.com>",
          "timestamp": "2026-11-22T08:19:58-03:00",
          "tree_id": "746c680ce71487d324b8b5653558355d185c0274",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/dec07056d3e9524441ceba53b478f78265421699"
        },
        "date": 1795347571121,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12638248,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10249592,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12636399,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2704374,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 859399,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 233899,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 85272,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26101,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1897633,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 653398,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 69444,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12780,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1238612,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2301930,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 755739,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24468,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1284483,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41825,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "c0b350b05dfecc5eb094b52fb540e73d898207cf",
          "message": "perf(message): reuse computed protobuf size across live retention and commit batching (#2083)",
          "timestamp": "2026-11-22T09:17:54-03:00",
          "tree_id": "8c522f5d6ad1c31a55a1f6a12dfa35f5d0386365",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/c0b350b05dfecc5eb094b52fb540e73d898207cf"
        },
        "date": 1795353590232,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12638504,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10249912,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12640487,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2704726,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 859399,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 233899,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 85272,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26101,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1897633,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 653398,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 69444,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12780,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1238612,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2301930,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 755739,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24468,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1284623,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41827,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "62c2544ea0c6d556fa4047ee5a4494f1821c2bb8",
          "message": "perf(retention): compact completed replay reservations in single retain_mut pass (#2087)",
          "timestamp": "2026-11-22T09:19:02-03:00",
          "tree_id": "cceeeacf2c9a5272eb020fb7c6a74e2aab6fd892",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/62c2544ea0c6d556fa4047ee5a4494f1821c2bb8"
        },
        "date": 1795354160600,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12638632,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10249976,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12640479,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2704734,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 859399,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 233899,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 85272,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26101,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1897633,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 653398,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 69444,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12780,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1238612,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2301930,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 755739,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24468,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1284781,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41831,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "9c38128079d05c51bb1e23ee6e426a5d0782bd26",
          "message": "ci(codspeed): compile client benchmarks with 2 parallel jobs (#2088)",
          "timestamp": "2026-11-22T10:24:54-03:00",
          "tree_id": "2c43b77508e546b9f143d4fc98ea0bceca0e7254",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/9c38128079d05c51bb1e23ee6e426a5d0782bd26"
        },
        "date": 1795356172410,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12639016,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10250360,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12640479,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2705153,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 859399,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 233899,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 85272,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26101,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1897633,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 653398,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 69444,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12780,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1238612,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2301930,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 755739,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24468,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1284857,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41833,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "85f897a216559b368ed1df41b328c3cbf56a5a9c",
          "message": "perf(cache): reuse shared mapping for identical lid-pn re-observations (#2086)",
          "timestamp": "2026-11-22T10:24:37-03:00",
          "tree_id": "75ed6cd3d84f66217bfbd80bc172d1a023c04f44",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/85f897a216559b368ed1df41b328c3cbf56a5a9c"
        },
        "date": 1795356250644,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12639016,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10250360,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12640479,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2705153,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 859399,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 233899,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 85272,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26101,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1897633,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 653398,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 69444,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12780,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1238612,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2301930,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 755739,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24468,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1284857,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41833,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "7e8820c06cbe94a36fc57a439883cef37be13e14",
          "message": "chore(deps): update url to 2.5.9 (fixes RUSTSEC-2026-0592) (#2089)",
          "timestamp": "2026-11-22T10:26:19-03:00",
          "tree_id": "3fe0c9b4f141f624649e71e61daabd183b488c28",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/7e8820c06cbe94a36fc57a439883cef37be13e14"
        },
        "date": 1795356463047,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12639016,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10250360,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12640479,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2705153,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 859399,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 233899,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 85272,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26101,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1897633,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 653398,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 69444,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12780,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1238612,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2301930,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 755739,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24468,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1284857,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41833,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "3d6b73710e78beb453cd18d16bf9bf76f40b4cd7",
          "message": "perf(voip): reuse stack scratch for MLow subframe CELP decoding (#2090)",
          "timestamp": "2026-11-22T12:05:25-03:00",
          "tree_id": "f98020b6b4bde98b054ec2cb6404ed6084b3eef1",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/3d6b73710e78beb453cd18d16bf9bf76f40b4cd7"
        },
        "date": 1795360724888,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12639016,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10250360,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12640479,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2705153,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 859399,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 233899,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 85272,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26101,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1897633,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 653398,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 69444,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12780,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1238612,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2301930,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 755739,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24468,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1284857,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41833,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "e7ead52b454787a06ae9bfb2b0e6b70e98626d9b",
          "message": "ci(codspeed): increase benchmark timeout for core shard to 50m (#2091)",
          "timestamp": "2026-11-22T12:13:43-03:00",
          "tree_id": "e46f07262b74cc9b16e97f5c7795d7027646f3db",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/e7ead52b454787a06ae9bfb2b0e6b70e98626d9b"
        },
        "date": 1795361838875,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12639016,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10250360,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12640479,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2705153,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 859399,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 233899,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 85272,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26101,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1897633,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 653398,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 69444,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12780,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1238612,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2301930,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 755739,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24468,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1284857,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41833,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "aff3102a0288a98c1bd427f332019ce4410c17e9",
          "message": "perf(send): outline cold LID query and box prepare_dm_stanza future (#2093)",
          "timestamp": "2026-11-22T13:29:00-03:00",
          "tree_id": "9a2c4775ce9e923a374b9b19601442114bc4c2a2",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/aff3102a0288a98c1bd427f332019ce4410c17e9"
        },
        "date": 1795366008574,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12639656,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10250936,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12640487,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2705593,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 859399,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 233899,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 85272,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26101,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1897633,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 653398,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 69444,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12780,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1238684,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2301930,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 755739,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24468,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1285048,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41855,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "8a618c4dc28fc2a0d3cac1cfbc24dcaa750e72f2",
          "message": "perf(binary): add NodeBuilder::children_vec to avoid vector re-allocations (#2094)",
          "timestamp": "2026-11-22T14:02:51-03:00",
          "tree_id": "07d7320cfb2e42bbcff90a20cbc865e52e64ae67",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/8a618c4dc28fc2a0d3cac1cfbc24dcaa750e72f2"
        },
        "date": 1795367873283,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12638120,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10249400,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12636391,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2705161,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 858298,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 233899,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 85272,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26101,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1897633,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 653398,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 69444,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12780,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1238684,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2301930,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 755739,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24468,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1285048,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41855,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "2f2da0fb6ed5f5b115e1bffc4952864b2780bcd7",
          "message": "perf(send): use message_encrypt_serialized for pairwise retry and peer messages (#2095)",
          "timestamp": "2026-11-22T14:22:21-03:00",
          "tree_id": "52669f3ace113986bc142b0310dbc2d2c0025ab6",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/2f2da0fb6ed5f5b115e1bffc4952864b2780bcd7"
        },
        "date": 1795370878782,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12636456,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10247864,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12636375,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2704967,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 858104,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 232976,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 85272,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26101,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1897633,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 653398,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 69444,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12780,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1238491,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2301930,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 755778,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24469,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1284958,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41849,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "114827586+autofix-ci[bot]@users.noreply.github.com",
            "name": "autofix-ci[bot]",
            "username": "autofix-ci[bot]"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "11e652e28ff59d4ebb6415f44c37be8166cdbf33",
          "message": "[autofix.ci] apply automated fixes",
          "timestamp": "2026-11-22T18:08:52Z",
          "tree_id": "735714fee21b3d94162e10d0983474a35474ec71",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/11e652e28ff59d4ebb6415f44c37be8166cdbf33"
        },
        "date": 1795371321296,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12636456,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10247864,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12636375,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2704967,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 858104,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 232976,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 85272,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26101,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1897633,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 653398,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 69444,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12780,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1238491,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2301930,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 755778,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24469,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1284958,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41849,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "117304815+codspeed[bot]@users.noreply.github.com",
            "name": "codspeed[bot]",
            "username": "codspeed[bot]"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "726d5dca7fa283ed8c4a7b59743d162d0d908825",
          "message": "perf(signal): run the X25519 ladder with BMI2 mulx when available (#2096)\n\nCo-authored-by: codspeed[bot] <117304815+codspeed[bot]@users.noreply.github.com>",
          "timestamp": "2026-11-22T19:04:26-03:00",
          "tree_id": "4dea1339b94c6a4e648b3c9967afc27cc02ccee5",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/726d5dca7fa283ed8c4a7b59743d162d0d908825"
        },
        "date": 1795385839219,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12646440,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10257656,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12644575,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2704967,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 858104,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 242763,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 85272,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26101,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1897633,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 653398,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 69444,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12780,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1238491,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2301930,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 755778,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24469,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1284958,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41849,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "117304815+codspeed[bot]@users.noreply.github.com",
            "name": "codspeed[bot]",
            "username": "codspeed[bot]"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "4d306ecaa87b4ff1f7a458e6dd0c93a33bea8f92",
          "message": "perf(signal): share one field inversion between ratchet keygen and agreement (#2097)\n\nCo-authored-by: codspeed[bot] <117304815+codspeed[bot]@users.noreply.github.com>",
          "timestamp": "2026-11-22T21:49:55-03:00",
          "tree_id": "bba361038b571cc8f94c4006e3547d250cec6cf3",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/4d306ecaa87b4ff1f7a458e6dd0c93a33bea8f92"
        },
        "date": 1795395629926,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12655784,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10266808,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12656839,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2704967,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 858104,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 251872,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 85272,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26101,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1897633,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 653398,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 69444,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12780,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1238491,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2301930,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 755929,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24471,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1285470,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41856,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "117304815+codspeed[bot]@users.noreply.github.com",
            "name": "codspeed[bot]",
            "username": "codspeed[bot]"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "46a925d088839c8faa457e69d190fdbed8672004",
          "message": "perf(signal): skip the carry pass of X25519 ladder subtractions (#2098)\n\nCo-authored-by: codspeed[bot] <117304815+codspeed[bot]@users.noreply.github.com>",
          "timestamp": "2026-11-22T22:35:53-03:00",
          "tree_id": "ab0a19f92707c2c501666f915c01c0b947cc8961",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/46a925d088839c8faa457e69d190fdbed8672004"
        },
        "date": 1795398425994,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12654504,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10265528,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12652743,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2704967,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 858104,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 250564,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 85272,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26101,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1897633,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 653398,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 69444,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12780,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1238491,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2301930,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 755929,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24471,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1285470,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41856,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "114604938+zyl71@users.noreply.github.com",
            "name": "zyl71",
            "username": "zyl71"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "8e1ed5b2d4e4f57ea678898e19b7a11769a60b13",
          "message": "chore(deps): remove 2 advisory ignore entries that no longer match Cargo.lock (#2100)",
          "timestamp": "2026-11-22T23:12:23-03:00",
          "tree_id": "d16e405c5f5f64fa4e1dfbc98173c3d627ef8a56",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/8e1ed5b2d4e4f57ea678898e19b7a11769a60b13"
        },
        "date": 1795401165209,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12654504,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10265528,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12652743,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2704967,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 858104,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 250564,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 85272,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26101,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1897633,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 653398,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 69444,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12780,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1238491,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2301930,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 755929,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24471,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1285470,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41856,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "117304815+codspeed[bot]@users.noreply.github.com",
            "name": "codspeed[bot]",
            "username": "codspeed[bot]"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "7a2015446b8ef6fbb57a8353e9efae8315a872f7",
          "message": "perf(signal): run the BMI2 X25519 ladder on radix-2^64 limbs (#2101)\n\nCo-authored-by: codspeed[bot] <117304815+codspeed[bot]@users.noreply.github.com>",
          "timestamp": "2026-11-23T00:14:23-03:00",
          "tree_id": "cbcc306201c85e7acf66c2ee98bbc9686c3726ca",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/7a2015446b8ef6fbb57a8353e9efae8315a872f7"
        },
        "date": 1795404727915,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12652200,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10263224,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12652743,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2704967,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 858104,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 248286,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 85272,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26101,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1897633,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 653398,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 69444,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12780,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1238491,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2301930,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 755929,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24471,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1285470,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41856,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "117304815+codspeed[bot]@users.noreply.github.com",
            "name": "codspeed[bot]",
            "username": "codspeed[bot]"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "94877bedb6cd473864f9f6b332a5c13d5fbef789",
          "message": "perf(signal): run X25519 keygen and field inversion on radix-2^64 limbs with BMI2 (#2102)\n\nCo-authored-by: codspeed[bot] <117304815+codspeed[bot]@users.noreply.github.com>",
          "timestamp": "2026-11-23T01:14:10-03:00",
          "tree_id": "67f6ce58f2db98cb61ecbfe80bcefd7fc079efc1",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/94877bedb6cd473864f9f6b332a5c13d5fbef789"
        },
        "date": 1795408120809,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12706600,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10292792,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12706007,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2704994,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 858216,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 277675,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 85272,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26101,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1897633,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 653398,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 69444,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12780,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1238491,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2301930,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 755929,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24471,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1285470,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41856,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "117304815+codspeed[bot]@users.noreply.github.com",
            "name": "codspeed[bot]",
            "username": "codspeed[bot]"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "9322c004832da78fdd11729ce4c6dd0a8cbd4305",
          "message": "perf(signal): SSE2 constant-time table select in BMI2 mul_base, reorder ladder step (#2103)\n\nCo-authored-by: codspeed[bot] <117304815+codspeed[bot]@users.noreply.github.com>",
          "timestamp": "2026-11-23T10:37:47-03:00",
          "tree_id": "5f9eba9062b502226a56134acc5377fdcf62de36",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/9322c004832da78fdd11729ce4c6dd0a8cbd4305"
        },
        "date": 1795442884637,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12708648,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10294840,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12710103,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2704994,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 858216,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 279770,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 85272,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26101,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1897633,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 653398,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 69444,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12780,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1238491,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2301930,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 755929,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24471,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1285470,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41856,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "b8a159749573570668af02c55ecffc2493e59aad",
          "message": "chore(ci): pin sccache to v0.19.0 to avoid daemon startup timeout in 0.20.0 (#2104)",
          "timestamp": "2026-11-23T11:15:45-03:00",
          "tree_id": "302106f422baed8bcf0ea9529855ea190675afa0",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/b8a159749573570668af02c55ecffc2493e59aad"
        },
        "date": 1795444285768,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12708648,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10294840,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12710103,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2704994,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 858216,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 279770,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 85272,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26101,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1897633,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 653398,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 69444,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12780,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1238491,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2301930,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 755929,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24471,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1285470,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41856,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "fee3933a365dc62adf325ff4106add56aa03a7e2",
          "message": "fix(core): zeroize key material, guard empty slice views, and bound shutdown sends (#2106)",
          "timestamp": "2026-11-23T16:37:10-03:00",
          "tree_id": "a2a5fd831ca84967f5f36b13e977ba37ec29ba0b",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/fee3933a365dc62adf325ff4106add56aa03a7e2"
        },
        "date": 1795463224689,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12718504,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10304120,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12718347,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2706076,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 857690,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112731,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 280173,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 85221,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 30097,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1897633,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 654044,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 71070,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12780,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1239892,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2302544,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 755933,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24472,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1285607,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41858,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "113f86afb51e4fea60750cef9bdb2dc24890b27d",
          "message": "perf(wacore): stabilize confirm_durable_checkpoint benchmark (#2107)",
          "timestamp": "2026-11-23T17:35:49-03:00",
          "tree_id": "36342c81ae388b723a718cbaf773c3606c81a96a",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/113f86afb51e4fea60750cef9bdb2dc24890b27d"
        },
        "date": 1795467566369,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12718504,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10304120,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12718347,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2706076,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 857690,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112731,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 280173,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 85221,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 30097,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1897633,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 654044,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 71070,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12780,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1239892,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2302544,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 755933,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24472,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1285607,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41858,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "49699333+dependabot[bot]@users.noreply.github.com",
            "name": "dependabot[bot]",
            "username": "dependabot[bot]"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "5c4e52bd31bb78773cbe852a5a30bc754c1f0970",
          "message": "chore(deps): bump the cargo-major group with 2 updates (#2109)\n\nSigned-off-by: dependabot[bot] <support@github.com>\nCo-authored-by: dependabot[bot] <49699333+dependabot[bot]@users.noreply.github.com>\nCo-authored-by: João Lucas <jlucaso@hotmail.com>",
          "timestamp": "2026-11-23T20:09:21-03:00",
          "tree_id": "3839e317dbf2eb003598881b04ce040f54bf6a4b",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/5c4e52bd31bb78773cbe852a5a30bc754c1f0970"
        },
        "date": 1795476775586,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12560424,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10146424,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12558643,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2705672,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 856182,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112731,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 280136,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 85221,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29959,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1747285,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 654099,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 71078,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12780,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1235135,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2302007,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 755791,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24470,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1285598,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41857,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "49699333+dependabot[bot]@users.noreply.github.com",
            "name": "dependabot[bot]",
            "username": "dependabot[bot]"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "d0bee1224454ed669682b048335940ee66a81dc1",
          "message": "chore(deps): bump the cargo group with 10 updates (#2108)\n\nSigned-off-by: dependabot[bot] <support@github.com>\nCo-authored-by: dependabot[bot] <49699333+dependabot[bot]@users.noreply.github.com>",
          "timestamp": "2026-11-23T20:09:02-03:00",
          "tree_id": "29db78f8b2c407b5ffc8a8240de8b7482afa7c5c",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/d0bee1224454ed669682b048335940ee66a81dc1"
        },
        "date": 1795476784326,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12560424,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10146424,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12558643,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2705672,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 856182,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112731,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 280136,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 85221,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29959,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1747285,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 654099,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 71078,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12780,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1235135,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2302007,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 755791,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24470,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1285598,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41857,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "117304815+codspeed[bot]@users.noreply.github.com",
            "name": "codspeed[bot]",
            "username": "codspeed[bot]"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "01d7eec25bef2da063088f14a3367ef1f95b9e43",
          "message": "perf(signal): segmented AVX2 tables for prepared XEdDSA verification (#2105)\n\nCo-authored-by: codspeed[bot] <117304815+codspeed[bot]@users.noreply.github.com>\nCo-authored-by: João Lucas <jlucaso@hotmail.com>",
          "timestamp": "2026-11-23T20:09:53-03:00",
          "tree_id": "ada04cfc42174ee18ff86394e8316965a167585e",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/01d7eec25bef2da063088f14a3367ef1f95b9e43"
        },
        "date": 1795476884249,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12614440,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10178872,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12616203,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2705672,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 856182,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112731,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 311733,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 85221,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29959,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1747285,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 654099,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 71078,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12780,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1235859,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2302007,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 755791,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24470,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1285598,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41857,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "107017350+Salientekill@users.noreply.github.com",
            "name": "Salientekill",
            "username": "Salientekill"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "14da2200a8f4455235e72a008f48e022b29debdd",
          "message": "fix(send): unwrap audioStickerMessage like the other sticker wrappers (#2110)\n\nCo-authored-by: Salientekill <Salientekill@users.noreply.github.com>",
          "timestamp": "2026-11-23T21:49:03-03:00",
          "tree_id": "3f8f87f0ef1a968039cf7be2c1a25db4286f6b8b",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/14da2200a8f4455235e72a008f48e022b29debdd"
        },
        "date": 1795483297441,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12614440,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10178936,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12616203,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2705672,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 856272,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112731,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 311733,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 85221,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29959,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1747285,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 654099,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 71078,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12780,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1235859,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2302007,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 756032,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24473,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1285598,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41857,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "3ad4d10dec9d86633d2641e6973a47a4ea1602ff",
          "message": "perf(bench): profile callback, edit latency and heap allocations in CodSpeed (#2112)",
          "timestamp": "2026-11-23T21:49:38-03:00",
          "tree_id": "25a01420d2c089e7d60a774874c0854f70a9118d",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/3ad4d10dec9d86633d2641e6973a47a4ea1602ff"
        },
        "date": 1795484439273,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12614440,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10178936,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12616203,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2705672,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 856272,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112731,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 311733,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 85221,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29959,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1747285,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 654099,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 71078,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12780,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1235859,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2302007,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 756032,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24473,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1285598,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41857,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "5db6eb8d31a5e381877c43cc5a9c7c0bf7bef6cc",
          "message": "fix(windows): resolve cross-platform test failures, CRLF attributes, and file append handling (#2113)",
          "timestamp": "2026-11-24T00:01:51-03:00",
          "tree_id": "ca789ca4c7f63d05ac939287f3da2b0969132d55",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/5db6eb8d31a5e381877c43cc5a9c7c0bf7bef6cc"
        },
        "date": 1795490266764,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12614440,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10178936,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12616203,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2705672,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 856272,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112731,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 311733,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 85221,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29959,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1747285,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 654099,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 71078,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12780,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1235859,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2302007,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 756046,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24473,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1285598,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41857,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "107017350+Salientekill@users.noreply.github.com",
            "name": "Salientekill",
            "username": "Salientekill"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "02983588af1e10ebaa26e1211ee4493f5945450b",
          "message": "fix(signal): scope the ConstantTimeEq import to the AVX2 path in verify_prepared (#2116)\n\nCo-authored-by: Salientekill <Salientekill@users.noreply.github.com>",
          "timestamp": "2026-11-24T00:20:52-03:00",
          "tree_id": "9952c0d03286c9d9e1aadadf5a12e0a5d54b595f",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/02983588af1e10ebaa26e1211ee4493f5945450b"
        },
        "date": 1795491487501,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12614440,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10178936,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12616203,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2705672,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 856272,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112731,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 311733,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 85221,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29959,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1747285,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 654099,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 71078,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12780,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1235859,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2302007,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 756046,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24473,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1285598,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41857,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "6f5d86748dcdaa072d6bfd7d83acc0fe9be4b1ec",
          "message": "fix(group): prevent mass ban on participant changes and retain metadata in-place (#2114)",
          "timestamp": "2026-11-24T02:30:51-03:00",
          "tree_id": "7de76f676b1a144f2164fef5ef6b7704e31436c4",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/6f5d86748dcdaa072d6bfd7d83acc0fe9be4b1ec"
        },
        "date": 1795498722346,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12625960,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10185784,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12620571,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2709920,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 856416,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112731,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 311733,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 85221,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29959,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1749749,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 654099,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 71078,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12780,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1235758,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2302029,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 758852,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24481,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1287699,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41881,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "5946a1106265fdc6c2d2cdb0dac092ca49ac12a9",
          "message": "perf(send): optimize quote context assembly, edit message boxing, and dispatch borrowing (#2115)",
          "timestamp": "2026-11-24T02:30:20-03:00",
          "tree_id": "5cb1573bbc2c87b42f6758d3e60d0112f4859618",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/5946a1106265fdc6c2d2cdb0dac092ca49ac12a9"
        },
        "date": 1795498777259,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12614184,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10178552,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12616155,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2703189,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 856416,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112731,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 311733,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 85221,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29959,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1749749,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 654099,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 71078,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12780,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1235473,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2301858,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 758852,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24481,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1285617,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41857,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "4d82cf9f084c3744bfd9a37471cf4e389f2a397f",
          "message": "fix(send): include hosted devices in 1:1 DM fan-out for WhatsApp Business Coexistence (#2117) (#2118)",
          "timestamp": "2026-11-24T12:06:18-03:00",
          "tree_id": "16b6efa456bf5d9fbe0f0b5ec447a5bb9f201f81",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/4d82cf9f084c3744bfd9a37471cf4e389f2a397f"
        },
        "date": 1795534089981,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12625448,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10185016,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12620539,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2708506,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 856416,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112793,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 311733,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 85221,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29959,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1749749,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 654099,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 71078,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12780,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1236321,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2302029,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 758852,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24481,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1287894,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41892,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "franklinbaldo@gmail.com",
            "name": "Franklin Silveira Baldo",
            "username": "franklinbaldo"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "91fbb7872e273d8071fe5e5d6d30b28edb16188b",
          "message": "fix(demo): only relay 🦀send commands from the linked account (#2120)",
          "timestamp": "2026-11-24T19:19:06-03:00",
          "tree_id": "6c030b44792d239356787de55496183992dccc6d",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/91fbb7872e273d8071fe5e5d6d30b28edb16188b"
        },
        "date": 1795559327057,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12625704,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10185272,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12620539,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2708803,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 856416,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112793,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 311733,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 85221,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29959,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1749749,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 654099,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 71078,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12780,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1236321,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2302029,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 758852,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24481,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1287894,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41892,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "6e89a564cd3a28943df0e1896ec55120e59b21f8",
          "message": "refactor(errors): remove anyhow from the runtime (#2119)",
          "timestamp": "2026-11-26T00:32:28-03:00",
          "tree_id": "d3becc2f905b7da6cf5b382ef09c05c8dab77728",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/6e89a564cd3a28943df0e1896ec55120e59b21f8"
        },
        "date": 1795664729440,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12602920,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10181496,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12603114,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2716678,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 866763,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117845,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 304096,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 83255,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29915,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1726450,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 654074,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 66684,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14345,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1263625,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2284128,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 772351,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 23440,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1300287,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41875,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "d602a6992bcb1f20d936632f0adaea8fa03436d5",
          "message": "feat(proto): decouple generated protobuf API from runtime (#2121)",
          "timestamp": "2026-11-26T19:00:48-03:00",
          "tree_id": "51b6b112b4b23069ba6e27a14aa8b1f36d580168",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/d602a6992bcb1f20d936632f0adaea8fa03436d5"
        },
        "date": 1795731054129,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12465320,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10025080,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12464010,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2718983,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 870170,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117845,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 304096,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 83230,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29915,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1607997,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 658384,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 66770,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14426,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1235496,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2262421,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 770520,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 23490,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1294734,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41873,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "c03cb783aba8938f64e0246e63c5c6873d0ed9ed",
          "message": "fix(client): avoid edit future size assertion in consumers (#2124)",
          "timestamp": "2026-11-27T07:52:19-03:00",
          "tree_id": "532cf947903d001bd2e1a5e7de958d3799329f2c",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/c03cb783aba8938f64e0246e63c5c6873d0ed9ed"
        },
        "date": 1795777418632,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12465320,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10025080,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12464010,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2718983,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 870170,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117845,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 304096,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 83230,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29915,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1607997,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 658384,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 66770,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14426,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1235496,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2262421,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 770520,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 23490,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1294734,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41873,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "287e5344b90f30025dcecfd83325459cf88c7b8c",
          "message": "feat(proto): replace Buffa protobuf runtime (#2122)",
          "timestamp": "2026-11-27T13:05:47-03:00",
          "tree_id": "9cda5b1927bca204f38f20512f5c9dc90308cef8",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/287e5344b90f30025dcecfd83325459cf88c7b8c"
        },
        "date": 1795796624992,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12144040,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9703160,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12144322,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2718983,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 869573,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117845,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 304096,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 83230,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29915,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1285088,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 658321,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 66770,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14426,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1236276,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2263161,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 770481,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 23488,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1294498,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41869,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "dc5dd9306b7f6eebbaf74b719566132db47e1cac",
          "message": "perf: reduce SDK build artifacts and cache device queries (#2125)",
          "timestamp": "2026-11-28T00:05:11-03:00",
          "tree_id": "5d747201ca691818ab4e858d48aafa6e0308da1b",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/dc5dd9306b7f6eebbaf74b719566132db47e1cac"
        },
        "date": 1795835697026,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12061352,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9645048,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12059922,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2718958,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 869573,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117845,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 304096,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 83230,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29915,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1285088,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 634875,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 66770,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14426,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1228132,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2237024,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 770481,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 23488,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1294498,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41869,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "1df7c833812034ff88df7f0b2571a3960c9b0df4",
          "message": "perf(proto): stream Rust emission and reduce API check memory (#2126)",
          "timestamp": "2026-11-28T04:07:38-03:00",
          "tree_id": "746cf146590816e5db2889721f9b5caaaf53ea6e",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/1df7c833812034ff88df7f0b2571a3960c9b0df4"
        },
        "date": 1795850213193,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12061352,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9645048,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12059922,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2718958,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 869573,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117845,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 304096,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 83230,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29915,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1285088,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 634875,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 66770,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14426,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1228132,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2237024,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 770481,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 23488,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1294498,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41869,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "b422a8ed05132c65f410deb17f0f71b4fe4b4aae",
          "message": "perf(binary): reduce codec build artifacts (#2127)",
          "timestamp": "2026-11-28T06:47:32-03:00",
          "tree_id": "cd6ae510164d7e805574c141b6c1b50ff8f3e78c",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/b422a8ed05132c65f410deb17f0f71b4fe4b4aae"
        },
        "date": 1795859936581,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12061352,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9644984,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12059922,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2718958,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 869573,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117845,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 304096,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 83230,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29915,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1285088,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 634872,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 66684,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14432,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1228119,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2237087,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 770481,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 23488,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1294498,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41869,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "e5584d54d9930d3ec565e2a9afe0989e80c2c605",
          "message": "refactor(signal): separate flush snapshots from storage writes (#2128)",
          "timestamp": "2026-11-28T08:07:36-03:00",
          "tree_id": "b33053c8a188a587eaa39f34966198a36f9e69f4",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/e5584d54d9930d3ec565e2a9afe0989e80c2c605"
        },
        "date": 1795864654947,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12058664,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9642296,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12055866,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2718859,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 870637,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117944,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 300866,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 83230,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29915,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1285088,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 634812,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 66684,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14426,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1227597,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2237087,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 772942,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 23557,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1292951,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41816,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "40f726c08eaa3369eb2572d3073f716b5e9dc72e",
          "message": "perf(codegen): preserve unchanged descriptor files (#2129)",
          "timestamp": "2026-11-28T08:46:22-03:00",
          "tree_id": "eb0fede2d9c763fc039a1ad0e2962aa3f7530510",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/40f726c08eaa3369eb2572d3073f716b5e9dc72e"
        },
        "date": 1795867481819,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12058664,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9642296,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12055866,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2718859,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 870637,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117944,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 300866,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 83230,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29915,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1285088,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 634806,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 66684,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14432,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1227597,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2237087,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 772942,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 23557,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1292951,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41816,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "83b1e216bb0fe78b60e8d68031ad30b62322c046",
          "message": "perf(build): gate MLow descriptor checks on VoIP (#2130)",
          "timestamp": "2026-11-28T08:46:32-03:00",
          "tree_id": "b10bd49ca10a2bd0d2700314e3b9e6543d0ab42f",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/83b1e216bb0fe78b60e8d68031ad30b62322c046"
        },
        "date": 1795869331626,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12058664,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9642296,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12055866,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2718859,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 870637,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117944,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 300866,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 83230,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29915,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1285088,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 634812,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 66684,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14426,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1227597,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2237087,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 772942,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 23557,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1292951,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41816,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "b542872579509db737aae1add3c6e6229cb39a61",
          "message": "perf(proto): stream generated declarations (#2131)",
          "timestamp": "2026-11-28T12:53:15-03:00",
          "tree_id": "88719c5fc4759648adaf27394ba00ea77c93742d",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/b542872579509db737aae1add3c6e6229cb39a61"
        },
        "date": 1795882226601,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12058664,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9642296,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12055866,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2718859,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 870637,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117944,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 300866,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 83230,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29915,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1285088,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 634812,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 66684,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14426,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1227597,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2237087,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 772942,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 23557,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1292951,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41816,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "bfed60982f04ce685c612a6a45c53af9958a1456",
          "message": "perf(proto): speed up ASCII member name emission (#2132)",
          "timestamp": "2026-11-28T13:35:42-03:00",
          "tree_id": "aee3c0776e460f023b80a47d0192f4e83853ef6b",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/bfed60982f04ce685c612a6a45c53af9958a1456"
        },
        "date": 1795884495760,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12058664,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9642296,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12055866,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2718859,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 870637,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117944,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 300866,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 83230,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29915,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1285088,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 634812,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 66684,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14426,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1227597,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2237087,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 772942,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 23557,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1292951,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41816,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "feaa94b65887c44ce096be6e06f7a76a4f7c2590",
          "message": "perf(proto): compile owned view accessors on demand (#2134)",
          "timestamp": "2026-11-28T17:07:03-03:00",
          "tree_id": "356ae5c552897ecc8fbdc20ff9d8b1e4de456ed0",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/feaa94b65887c44ce096be6e06f7a76a4f7c2590"
        },
        "date": 1795897312806,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12058664,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9642296,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12055866,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2718859,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 870637,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117944,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 300866,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 83230,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29915,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1285088,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 634812,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 66684,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14426,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1227597,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2237087,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 772942,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 23557,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1292951,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41816,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "e4322e8f0a7033420646a09ea7045b689fec3491",
          "message": "fix(media): expose MediaRetryNotification.messageSecret and support reupload downloads (#2135)",
          "timestamp": "2026-11-28T17:54:27-03:00",
          "tree_id": "3ddcc7269cb8a44fd8f7cadc7ef203123a5d2d92",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/e4322e8f0a7033420646a09ea7045b689fec3491"
        },
        "date": 1795900142608,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12058280,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9641848,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12055930,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2718339,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 870903,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117944,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 300866,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 83230,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29915,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1285088,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 634812,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 66684,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14426,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1227597,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2236898,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 773199,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 23559,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1292954,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41818,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "b20b0074763eb4e56b9b333805f0fa0ef1885b3e",
          "message": "perf(proto): reuse generated module paths (#2136)",
          "timestamp": "2026-11-28T17:54:44-03:00",
          "tree_id": "99eefe8bc7cc710424da25a060f74f288dd9a93e",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/b20b0074763eb4e56b9b333805f0fa0ef1885b3e"
        },
        "date": 1795901274485,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12058280,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9641848,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12055930,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2718339,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 870903,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117944,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 300866,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 83230,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29915,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1285088,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 634812,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 66684,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14426,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1227597,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2236898,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 773199,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 23559,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1292954,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41818,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "2f295cad193cf837c6805a49133be0039bcdd3ff",
          "message": "perf(proto): precompute wire constants in unoptimized builds (#2143)",
          "timestamp": "2026-11-28T19:45:39-03:00",
          "tree_id": "7605124332123fae0b2ae7b98fa69dfe6d55e111",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/2f295cad193cf837c6805a49133be0039bcdd3ff"
        },
        "date": 1795910288712,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12058280,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9641848,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12055930,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2718339,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 870903,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117944,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 300866,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 83230,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29915,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1285088,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 634812,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 66684,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14426,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1227597,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2236898,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 773199,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 23559,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1292954,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41818,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "8fb034be4ea5df5fe5d8daed17250d81d268cbd3",
          "message": "fix(ci): measure frozen binary size bases for stacked PRs (#2144)",
          "timestamp": "2026-11-28T19:47:57-03:00",
          "tree_id": "88f6bc8734fe3b19ab5192ee0ad3a8aa6ce073ff",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/8fb034be4ea5df5fe5d8daed17250d81d268cbd3"
        },
        "date": 1795911110442,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12058280,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9641848,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12055930,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2718339,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 870903,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117944,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 300866,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 83230,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29915,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1285088,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 634812,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 66684,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14426,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1227597,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2236898,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 773199,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 23559,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1292954,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41818,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "44dfa4c3f901b0ce192cc078c6b035c17f8561c9",
          "message": "perf(proto): precompute defaults and defer clear in debug (#2147)",
          "timestamp": "2026-11-28T20:54:49-03:00",
          "tree_id": "82691724acd2745c964b52707b2170c6b15c866a",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/44dfa4c3f901b0ce192cc078c6b035c17f8561c9"
        },
        "date": 1795919395050,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12058280,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9641848,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12055930,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2718339,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 870903,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117944,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 300866,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 83230,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29915,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1285088,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 634806,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 66684,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14432,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1227597,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2236898,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 773199,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 23559,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1292954,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41818,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "f047b487d1d1df53afe47ebdf884eeedf65a6cc0",
          "message": "perf(proto): group debug wire mismatch arms (#2149)",
          "timestamp": "2026-11-29T00:34:17-03:00",
          "tree_id": "00e7c4811199def8e55523aec66a10dbda50dd84",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/f047b487d1d1df53afe47ebdf884eeedf65a6cc0"
        },
        "date": 1795924324919,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12058280,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9641848,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12055930,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2718339,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 870903,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117944,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 300866,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 83230,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29915,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1285088,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 634812,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 66684,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14426,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1227597,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2236898,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 773199,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 23559,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1292954,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41818,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "79aed5511b841c6bf23223d236c8dbce903b268d",
          "message": "perf(runtime): omit Tokio macros from default builds (#2150)",
          "timestamp": "2026-11-29T07:33:14-03:00",
          "tree_id": "f1e9ab2f7367b7aea73dcc3b937be7a963703adc",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/79aed5511b841c6bf23223d236c8dbce903b268d"
        },
        "date": 1795949100215,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12056360,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9640248,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12051650,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2718339,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 870903,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117944,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 300866,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 83230,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29915,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1285088,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 634812,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 66448,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14426,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1227518,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2235633,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 773199,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 23559,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1292592,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41799,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "ed9286c394dd7f96eb41b93b43b4fd2abeb8d635",
          "message": "perf(proto): reduce unoptimized decode work (#2151)",
          "timestamp": "2026-11-29T07:34:58-03:00",
          "tree_id": "f5739e7a0184b8932debe936634c6bf0b4e5a106",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/ed9286c394dd7f96eb41b93b43b4fd2abeb8d635"
        },
        "date": 1795949294827,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12056360,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9640248,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12051650,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2718339,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 870903,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117944,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 300866,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 83230,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29915,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1285088,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 634812,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 66448,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14426,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1227518,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2235633,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 773199,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 23559,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1292592,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41799,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "d94d406f599ff5c116189b3dd8d3bf18879283bb",
          "message": "perf(build): share generated protobuf validation (#2154)",
          "timestamp": "2026-11-29T10:37:46-03:00",
          "tree_id": "c3ee7110d82d3fae9c13edb2162200f7da78fd88",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/d94d406f599ff5c116189b3dd8d3bf18879283bb"
        },
        "date": 1795960243155,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12056488,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9640248,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12051778,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2718339,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 870903,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117944,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 300866,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 83230,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29915,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1285088,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 634803,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 66448,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14432,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1227521,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2235633,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 773199,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 23559,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1292592,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41799,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "4f8659679cc4d7ca507f6609489ef00953314c02",
          "message": "perf(build): share generated MEX types in debug builds (#2156)",
          "timestamp": "2026-11-29T15:25:57-03:00",
          "tree_id": "a6b325e914a620ae02c168fa81697bfe6b9cf301",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/4f8659679cc4d7ca507f6609489ef00953314c02"
        },
        "date": 1795977492608,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12056488,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9640248,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12051778,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2718339,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 870903,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117944,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 300866,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 83230,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29915,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1285088,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 634809,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 66448,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14426,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1227521,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2235633,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 773199,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 23559,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1292592,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41799,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "2c7c595c763a426706a5e75ca3bcbddfe723f0a8",
          "message": "perf(proto): share owned view handle methods in unoptimized builds (#2157)",
          "timestamp": "2026-11-29T15:26:41-03:00",
          "tree_id": "8987b657223728e345b00caee18cf8bf0af3b20b",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/2c7c595c763a426706a5e75ca3bcbddfe723f0a8"
        },
        "date": 1795977545270,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12056488,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9640248,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12051778,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2718339,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 870903,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117944,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 300866,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 83230,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29915,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1285088,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 634809,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 66448,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14426,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1227521,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2235633,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 773199,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 23559,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1292592,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41799,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "ad77bbd794de03c64742743ddc38d0a281eea553",
          "message": "perf(appstate): construct boxed chat events directly in debug (#2158)",
          "timestamp": "2026-11-29T16:16:30-03:00",
          "tree_id": "110ec9ce6154c5ef0699c5055c8d20cf14e4820f",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/ad77bbd794de03c64742743ddc38d0a281eea553"
        },
        "date": 1795980443750,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12056488,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9640248,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12051778,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2718339,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 870903,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117944,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 300866,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 83230,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29915,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1285088,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 634803,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 66448,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14432,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1227521,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2235633,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 773199,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 23559,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1292592,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41799,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "90fd737c9022e8bd85b5d8ca17d2bcbdc6768c86",
          "message": "feat(appstate): expose recoverable chat labels and memberships (#2153) (#2155)",
          "timestamp": "2026-11-29T22:11:35-03:00",
          "tree_id": "d29cdad1d8455955ca9cb04e109b09fe947415ea",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/90fd737c9022e8bd85b5d8ca17d2bcbdc6768c86"
        },
        "date": 1796001780291,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12027176,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9604856,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12025466,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2719010,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 875049,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117944,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 300866,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 83117,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29915,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1207787,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 668505,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 66448,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14432,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1228120,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2238639,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 782313,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 23869,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1293091,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41830,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "5dd861b7f0b8a5628343dba507131ec37c2d8cef",
          "message": "chore(release): prepare 0.8.0 (#2159)",
          "timestamp": "2026-11-29T23:31:25-03:00",
          "tree_id": "e9338bce581a12d95fad315e5a24f4a6dfd6ea60",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/5dd861b7f0b8a5628343dba507131ec37c2d8cef"
        },
        "date": 1796006558617,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12027048,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9604856,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12025522,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2719010,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 875049,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117944,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 300866,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 83117,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29915,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1207787,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 668505,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 66534,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14432,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1228145,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2238561,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 782313,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 23869,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1293091,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41830,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "jlucaso@hotmail.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "jlucaso@hotmail.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "distinct": true,
          "id": "f326af669b36263a23ecbf682ab64580098b1faa",
          "message": "fix(release): preserve the 0.8.0 baseline after squash merge",
          "timestamp": "2026-11-29T23:32:29-03:00",
          "tree_id": "078fe68af1a1d3fa938e280bbba0af8a2b58e5a3",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/f326af669b36263a23ecbf682ab64580098b1faa"
        },
        "date": 1796007125733,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12027048,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9604856,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12025522,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2719010,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 875049,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117944,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 300866,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 83117,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29915,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1207787,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 668511,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 66534,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14426,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1228145,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2238561,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 782313,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 23869,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1293091,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41830,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "carmine@paolino.me",
            "name": "Carmine Paolino",
            "username": "crmne"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "4f233642683e44902ee5982661a9bd529c161436",
          "message": "fix(voip): hold the last frame rotation and read signaling orientation in its direction (#2161)\n\nCo-authored-by: João Lucas <jlucaso@hotmail.com>",
          "timestamp": "2026-11-30T21:31:31-03:00",
          "tree_id": "711792821c06eaf52908d43fa367c255d2bb14e3",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/4f233642683e44902ee5982661a9bd529c161436"
        },
        "date": 1796087906703,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12027048,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9604856,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12025522,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2719010,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 875049,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117944,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 300866,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 83117,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29915,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1207787,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 668505,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 66534,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14432,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1228145,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2238561,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 782313,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 23869,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1293091,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41830,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "carmine@paolino.me",
            "name": "Carmine Paolino",
            "username": "crmne"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "901d193d8d5c89dae9d84049884552fa5f1c9ae0",
          "message": "fix(message): leave a Bot placeholder when a bot reply cannot be opened (#2163)\n\nCo-authored-by: João Lucas <jlucaso@hotmail.com>",
          "timestamp": "2026-11-30T21:32:43-03:00",
          "tree_id": "0eec8642e174935bdf7f61850a0a748d44a3d4f5",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/901d193d8d5c89dae9d84049884552fa5f1c9ae0"
        },
        "date": 1796088066046,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12026280,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9603832,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12025490,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2717775,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 875049,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117944,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 300866,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 83117,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29915,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1207787,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 668511,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 66534,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14426,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1228373,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2238561,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 782313,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 23869,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1293322,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41836,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "carmine@paolino.me",
            "name": "Carmine Paolino",
            "username": "crmne"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "0b5e92fab91374be93eb15b31c18cee2aed6779c",
          "message": "fix(voip): keep pictures sent after a marker on a shared timestamp, and paced slices (#2162)\n\nCo-authored-by: João Lucas <jlucaso@hotmail.com>",
          "timestamp": "2026-11-30T21:38:12-03:00",
          "tree_id": "ec44310f3ec8161f3e1601a92af77d804621b5a3",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/0b5e92fab91374be93eb15b31c18cee2aed6779c"
        },
        "date": 1796088619592,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12026280,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9603832,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12025490,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2717775,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 875049,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117944,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 300866,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 83117,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29915,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1207787,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 668511,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 66534,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14426,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1228373,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2238561,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 782313,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 23869,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1293322,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41836,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "49699333+dependabot[bot]@users.noreply.github.com",
            "name": "dependabot[bot]",
            "username": "dependabot[bot]"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "2364cde5463dfea5f3979063f3ebfec87d7467f0",
          "message": "chore(deps): bump hashbrown from 0.15.5 to 0.17.1 in the cargo-major group (#2166)\n\nSigned-off-by: dependabot[bot] <support@github.com>\nCo-authored-by: dependabot[bot] <49699333+dependabot[bot]@users.noreply.github.com>\nCo-authored-by: João Lucas <jlucaso@hotmail.com>",
          "timestamp": "2026-11-30T21:38:54-03:00",
          "tree_id": "08c467d88b9b0063707c47f9a97a9f595df645e4",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/2364cde5463dfea5f3979063f3ebfec87d7467f0"
        },
        "date": 1796089745473,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12026408,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9604280,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12025378,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2717775,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 875049,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117944,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 300866,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 83117,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29915,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1208154,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 668074,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 66534,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14432,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1228792,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2238594,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 782206,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 23867,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1293215,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41834,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "49699333+dependabot[bot]@users.noreply.github.com",
            "name": "dependabot[bot]",
            "username": "dependabot[bot]"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "91747eac8e1fd0def91c328711e80cc817d981f2",
          "message": "chore(deps): bump CodSpeedHQ/action from 5.6.3 to 5.8.0 in the actions group (#2164)\n\nSigned-off-by: dependabot[bot] <support@github.com>\nCo-authored-by: dependabot[bot] <49699333+dependabot[bot]@users.noreply.github.com>\nCo-authored-by: João Lucas <jlucaso@hotmail.com>",
          "timestamp": "2026-11-30T23:08:21-03:00",
          "tree_id": "5c606d173f28af0bb7b5c287a6ee2941a19dbd6d",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/91747eac8e1fd0def91c328711e80cc817d981f2"
        },
        "date": 1796091569374,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12026408,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9604280,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12025378,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2717775,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 875049,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117944,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 300866,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 83117,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29915,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1208154,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 668080,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 66534,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14426,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1228792,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2238594,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 782206,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 23867,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1293215,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41834,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "49699333+dependabot[bot]@users.noreply.github.com",
            "name": "dependabot[bot]",
            "username": "dependabot[bot]"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "91c104ea7e5e443642a324e4d8ba5e407428a948",
          "message": "chore(deps): bump the cargo group with 7 updates (#2165)\n\nSigned-off-by: dependabot[bot] <support@github.com>\nCo-authored-by: dependabot[bot] <49699333+dependabot[bot]@users.noreply.github.com>",
          "timestamp": "2026-11-30T23:16:37-03:00",
          "tree_id": "7d7b31ef9ce06071361560415fd2ddbec15b50f0",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/91c104ea7e5e443642a324e4d8ba5e407428a948"
        },
        "date": 1796091925169,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12023464,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9601208,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12021218,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2715037,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 873892,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117269,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 300866,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 83117,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29915,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1208154,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 668074,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 66448,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14432,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1228348,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2240780,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 782215,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 23867,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1293215,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41834,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "fe8a00a815814d26e08866464eef79609936ac87",
          "message": "fix(labels): bind writes to a connection (#2168)",
          "timestamp": "2026-11-30T23:21:53-03:00",
          "tree_id": "2ffd55a92e261a740d0ea82d1db53e001a89fcb7",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/fe8a00a815814d26e08866464eef79609936ac87"
        },
        "date": 1796092293011,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12027944,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9605304,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12025402,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2718627,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 873892,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117269,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 300866,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 83117,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29915,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1208154,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 668080,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 66448,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14426,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1228836,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2240780,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 782215,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 23867,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1295026,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41903,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "117304815+codspeed[bot]@users.noreply.github.com",
            "name": "codspeed[bot]",
            "username": "codspeed[bot]"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "1aa9c8addc4874349795dcc233d12f4a61338c24",
          "message": "bench(wacore): batch retry budget and log clock rows (#2169)\n\nCo-authored-by: codspeed[bot] <117304815+codspeed[bot]@users.noreply.github.com>",
          "timestamp": "2026-12-01T00:34:03-03:00",
          "tree_id": "2dbad4ecb485a1661bae47ce853510235820a06f",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/1aa9c8addc4874349795dcc233d12f4a61338c24"
        },
        "date": 1796097088797,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12027944,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9605304,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12025402,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2718627,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 873892,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117269,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 300866,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 83117,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29915,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1208154,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 668080,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 66448,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14426,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1228836,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2240780,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 782215,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 23867,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1295026,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41903,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "117304815+codspeed[bot]@users.noreply.github.com",
            "name": "codspeed[bot]",
            "username": "codspeed[bot]"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "3e335089845bba1078ebe3ebdcf8d1875c405715",
          "message": "perf(signal): forward shared keygen/agreement and chain step through ProviderCrypto (#2170)\n\nCo-authored-by: codspeed[bot] <117304815+codspeed[bot]@users.noreply.github.com>",
          "timestamp": "2026-12-01T09:26:19-03:00",
          "tree_id": "28d5fd2bd96c78d20169789d6502df65f09cfa8a",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/3e335089845bba1078ebe3ebdcf8d1875c405715"
        },
        "date": 1796128754747,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12022696,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9600696,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12021178,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2718627,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 873319,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117269,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 296588,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 83252,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29915,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1208154,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 668080,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 66360,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14426,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1229273,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2240465,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 782016,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 23866,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1294721,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41901,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "117304815+codspeed[bot]@users.noreply.github.com",
            "name": "codspeed[bot]",
            "username": "codspeed[bot]"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "c0d5bac823da23e23d0b749de947241fb5e67000",
          "message": "bench(wacore): batch protobuf_benchmark rows (#2172)\n\nCo-authored-by: codspeed[bot] <117304815+codspeed[bot]@users.noreply.github.com>",
          "timestamp": "2026-12-01T09:56:51-03:00",
          "tree_id": "9bd8fb0cf0e4cbf9348328991ff02cc30d0354cd",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/c0d5bac823da23e23d0b749de947241fb5e67000"
        },
        "date": 1796130391350,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12022696,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9600696,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12021178,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2718627,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 873319,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117269,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 296588,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 83252,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29915,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1208154,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 668080,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 66360,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14426,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1229273,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2240465,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 782016,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 23866,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1294721,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41901,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "00e39065facbc463ea6e69b53bbf72673a27d0f4",
          "message": "perf: reuse upload buffers and reduce Signal receive and setup work (#2173)",
          "timestamp": "2026-12-01T13:11:53-03:00",
          "tree_id": "2e73dc5193afb0f6803f00da2411d38f68cec931",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/00e39065facbc463ea6e69b53bbf72673a27d0f4"
        },
        "date": 1796142179444,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12041256,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9618488,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12041682,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2718380,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 873319,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117269,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 313018,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 83349,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29915,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1208154,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 668074,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 66360,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14432,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1230679,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2240465,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 783805,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 23908,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1295659,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41932,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "1d97be5e6e4278121a24bd17e99d0f0a3dbdbe3b",
          "message": "feat(labels): write complete guarded chat list definitions (#2176)",
          "timestamp": "2026-12-01T15:17:32-03:00",
          "tree_id": "fe3a6bb6af30d9c64e39f6c033a053197dc9f27c",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/1d97be5e6e4278121a24bd17e99d0f0a3dbdbe3b"
        },
        "date": 1796151284272,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12041256,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9618488,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12041682,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2718380,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 873319,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117269,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 313018,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 83349,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29915,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1208154,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 668074,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 66360,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14432,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1230679,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2240465,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 783805,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 23908,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1295659,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41932,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "3aedaaaa5e5bb8e3963ee31d3e0f7930bbe755a0",
          "message": "feat(mobile): add native companion login and scoped approval (#2174)",
          "timestamp": "2026-12-02T10:52:07-03:00",
          "tree_id": "865fae903cc9edd771ae4a151eef83ee26c8afa3",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/3aedaaaa5e5bb8e3963ee31d3e0f7930bbe755a0"
        },
        "date": 1796221010810,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12057000,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9632760,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12058154,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2724306,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 876649,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117269,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 313018,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 83349,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29915,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1208154,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 671173,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 66360,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14426,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1233107,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2239789,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 784928,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 23922,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1298352,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 42026,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "5b90df1959a118cf3331465745724299fe1cefa3",
          "message": "feat(mobile): support typed registration consent (#2178)",
          "timestamp": "2026-12-02T16:04:41-03:00",
          "tree_id": "47cbe24d091585a87a1c84a065aa88974b5ba47c",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/5b90df1959a118cf3331465745724299fe1cefa3"
        },
        "date": 1796239299735,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12057000,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9632760,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12058154,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2724306,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 876649,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117269,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 313018,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 83349,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29915,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1208154,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 671167,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 66360,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14432,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1233107,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2239789,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 784928,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 23922,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1298352,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 42026,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "304256c2ee711c20239f5ee24543f0ef915e9825",
          "message": "perf(client): route stanzas without per-client handler allocations (#2181)",
          "timestamp": "2026-12-02T19:33:19-03:00",
          "tree_id": "0f7f44ef54b4c109d3c724c3a6335e05121eb54c",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/304256c2ee711c20239f5ee24543f0ef915e9825"
        },
        "date": 1796252375957,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12045224,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9623416,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12044946,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2716952,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 876649,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117269,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 313018,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 83349,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29915,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1208154,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 671167,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 66360,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14432,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1231308,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2239789,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 784928,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 23922,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1295880,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41903,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "70aabc001e9731ea14ef7e56fd1fadf8ab68b3d1",
          "message": "perf(iq): validate successful replies without allocations (#2182)",
          "timestamp": "2026-12-02T20:00:43-03:00",
          "tree_id": "8ac0285c5bc11be0f32d70778c0e951af9e983ea",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/70aabc001e9731ea14ef7e56fd1fadf8ab68b3d1"
        },
        "date": 1796253490325,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12040616,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9618744,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12040874,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2726933,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 876465,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117269,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 313018,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 83349,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29915,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1208154,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 671167,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 66360,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14432,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1216904,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2239789,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 784949,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 23916,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1295800,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41905,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "222f1e563e883837a6e33b0e7cb6cbe3ed84cacb",
          "message": "perf(reporting): serialize nested token fields in one buffer (#2183)",
          "timestamp": "2026-12-02T20:26:44-03:00",
          "tree_id": "5739466c3e16916b23f54ee08bbc005ff46443b5",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/222f1e563e883837a6e33b0e7cb6cbe3ed84cacb"
        },
        "date": 1796254633709,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12039336,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9617592,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12036794,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2726933,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 875287,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117269,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 313018,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 83349,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29915,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1208154,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 671167,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 66360,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14432,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1216904,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2239789,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 784406,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 23905,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1295800,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41905,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "4bfb7c31897649d4ce0b083e04ae8acb3e4a1e7f",
          "message": "perf(send): preserve typed message IDs through stanza construction (#2184)",
          "timestamp": "2026-12-02T20:27:19-03:00",
          "tree_id": "25541a0d2e562d6e30f9f2a152f6e42288c177e6",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/4bfb7c31897649d4ce0b083e04ae8acb3e4a1e7f"
        },
        "date": 1796255664636,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12040104,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9618040,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12036882,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2725466,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 877148,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117599,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 313018,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 83349,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29915,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1208154,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 671173,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 66360,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14426,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1216904,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2239512,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 784711,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 23918,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1295800,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41905,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "d42b53efe96c629f9c7834ae0daa7f5f6940eb2c",
          "message": "perf(iq): avoid copies of outbound request IDs (#2185)",
          "timestamp": "2026-12-02T21:15:47-03:00",
          "tree_id": "96ea576e6e9fde100466885b8eda4049ccb68044",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/d42b53efe96c629f9c7834ae0daa7f5f6940eb2c"
        },
        "date": 1796259096076,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12036904,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9614776,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12036930,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2722090,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 877634,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117216,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 313018,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 83349,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29915,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1208154,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 671167,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 66360,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14432,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1216904,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2239512,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 784769,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 23919,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1295718,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41901,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "a797e389b1e774fbf97c92950cbfbc1ac7410663",
          "message": "perf(sqlite): avoid repreparing Signal record lookups (#2186)",
          "timestamp": "2026-12-02T21:29:21-03:00",
          "tree_id": "3ef59506691ac7ec5ddc8ec09a7f46398065cde5",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/a797e389b1e774fbf97c92950cbfbc1ac7410663"
        },
        "date": 1796259132413,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12036520,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9614392,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12036930,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2722090,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 877634,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117216,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 313018,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 83349,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29915,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1208154,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 670745,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 66360,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14426,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1216904,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2239512,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 784769,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 23919,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1295718,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41901,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "559e7679ba2c4ad1732d57e3f25039a4cb084ff8",
          "message": "perf(sqlite): pack pending journal lookup keys (#2187)",
          "timestamp": "2026-12-03T11:09:04-03:00",
          "tree_id": "9561a58badb86342d0056adfb526f2a493300658",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/559e7679ba2c4ad1732d57e3f25039a4cb084ff8"
        },
        "date": 1796307497942,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12035880,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9613496,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12032866,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2722090,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 877634,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117216,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 313018,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 83349,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29915,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1208154,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 670031,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 66360,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14426,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1216717,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2239573,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 784769,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 23919,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1295718,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41901,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "c52e89c49348b55461ffedc76ef20ea3a272ecdd",
          "message": "fix(labels): guard recovery of uninitialized projections (#2195)",
          "timestamp": "2026-12-03T12:38:37-03:00",
          "tree_id": "5ad03b41be1662793e8584b22e414dc8621056e5",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/c52e89c49348b55461ffedc76ef20ea3a272ecdd"
        },
        "date": 1796314025052,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12036264,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9613688,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12032882,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2722160,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 877634,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117216,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 313018,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 83349,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29915,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1208154,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 670025,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 66360,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14432,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1216810,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2239573,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 784769,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 23919,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1295962,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41911,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "Akin01@users.noreply.github.com",
            "name": "Ainul Yaqin",
            "username": "Akin01"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "eef32ab6b9b0be5fa9f015c0ee8f8eb9f342d07f",
          "message": "feat(pdo): request a full history sync on demand (#2192)\n\nCo-authored-by: João Lucas <jlucaso@hotmail.com>",
          "timestamp": "2026-12-03T12:54:53-03:00",
          "tree_id": "45dbddaddd1b5a77093fa1f60f46d0af4df73685",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/eef32ab6b9b0be5fa9f015c0ee8f8eb9f342d07f"
        },
        "date": 1796314167217,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12035624,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9613112,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12032898,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2721685,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 877634,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117216,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 313018,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 83349,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29915,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1208048,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 670031,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 66360,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14426,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1216810,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2239573,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 784782,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 23920,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1296558,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41898,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "efad30bcc7b00b220c4b2631ccf15dc9d2581234",
          "message": "fix(receive): pace offline pulls on transport ACK completion (#2194)",
          "timestamp": "2026-12-03T13:43:32-03:00",
          "tree_id": "96d9640733ada112ce7e5621b773c7b795aaf1a1",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/efad30bcc7b00b220c4b2631ccf15dc9d2581234"
        },
        "date": 1796317003469,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12036392,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9613688,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12037034,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2722598,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 877634,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117216,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 313018,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 83349,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29915,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1208048,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 670025,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 66360,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14432,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1216519,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2239573,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 784782,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 23920,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1296735,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41911,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "d1e0791fa3722f9d1664cefc4b0d51beef104aa0",
          "message": "feat: support scheduled chat messages (#2196)",
          "timestamp": "2026-12-03T16:14:31-03:00",
          "tree_id": "36afb240479028483a4252518a51b8e6bed70504",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/d1e0791fa3722f9d1664cefc4b0d51beef104aa0"
        },
        "date": 1796325845063,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12066472,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9637176,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12066522,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2733686,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 880412,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117861,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 313018,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 83349,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29915,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1208048,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 674492,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 66360,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14426,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1216181,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2244322,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 786611,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 23977,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1305543,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 42069,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "fc6060a32eb9eb56fc5228accd78ac20e49495d7",
          "message": "ci: adopt Mr. Boxington 2.0 across Rust workflows (#2198)",
          "timestamp": "2026-12-04T18:26:55-03:00",
          "tree_id": "61dc3861a0f45f297d77c2e1bb74360982889a27",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/fc6060a32eb9eb56fc5228accd78ac20e49495d7"
        },
        "date": 1796420301137,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12066472,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9637176,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12066522,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2733686,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 880412,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117861,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 313018,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 83349,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29915,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1208048,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 674492,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 66360,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14426,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1216181,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2244322,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 786611,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 23977,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1305543,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 42069,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "8fcf0f2ee29fafb8ac71f0830023b756334ef213",
          "message": "ci: reduce compilation in compatibility checks (#2200)",
          "timestamp": "2026-12-04T20:19:21-03:00",
          "tree_id": "7bc97c742adbc96221d5cdea218f93189e001d60",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/8fcf0f2ee29fafb8ac71f0830023b756334ef213"
        },
        "date": 1796426962846,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12066472,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9637176,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12066522,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2733686,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 880412,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117861,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 313018,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 83349,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29915,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1208048,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 674492,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 66360,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14426,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1216181,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2244322,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 786611,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 23977,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1305543,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 42069,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "5c6081570364bb5fa2da97aa1d95eed1fbc6be01",
          "message": "fix(tooling): update Wasmtime to 48.0.11 (#2201)",
          "timestamp": "2026-12-04T21:44:36-03:00",
          "tree_id": "83957248513412f1e319e078fb723c3e424f9421",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/5c6081570364bb5fa2da97aa1d95eed1fbc6be01"
        },
        "date": 1796431908343,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12066472,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9637176,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12066522,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2733686,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 880412,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117861,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 313018,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 83349,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29915,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1208048,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 674492,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 66360,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14426,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1216181,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2244322,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 786611,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 23977,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1305543,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 42069,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "6c717acaf315669699705a21c813f6877c82cd48",
          "message": "ci: use two Cargo jobs for Wasm checkout consumers (#2202)",
          "timestamp": "2026-12-04T21:46:18-03:00",
          "tree_id": "d2fe205280fdf16f6bbac7b94b9a19f83de0f8a9",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/6c717acaf315669699705a21c813f6877c82cd48"
        },
        "date": 1796432440294,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12066472,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9637176,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12066522,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2733686,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 880412,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117861,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 313018,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 83349,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29915,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1208048,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 674492,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 66360,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14426,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1216181,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2244322,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 786611,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 23977,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1305543,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 42069,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 653,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "christopherkapic@gmail.com",
            "name": "Christopher Kapic",
            "username": "christopher-kapic"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "f4eb3421a709ecdcd86012fb08173e6c4171143f",
          "message": "feat(tls): select crypto providers per adapter (#2203)\n\nCo-authored-by: João Lucas <jlucaso@hotmail.com>",
          "timestamp": "2026-12-05T11:51:37-03:00",
          "tree_id": "39db9ba1ac567053ba2caacd62d34663fe0cb4b3",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/f4eb3421a709ecdcd86012fb08173e6c4171143f"
        },
        "date": 1796482775573,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12070056,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9640376,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12070750,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2733686,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 880412,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117861,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 313018,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 83349,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29915,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1208048,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 674486,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67868,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14485,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1216240,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2245909,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 786611,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 23977,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1305523,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 42068,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 654,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "224e31c535c241cd57b3fe0eddcb64369381a914",
          "message": "perf(send): allocate the encrypted pipeline once (#2205)",
          "timestamp": "2026-12-06T18:25:33-03:00",
          "tree_id": "64d81ac83d7fa8af39785ca04c2ea249ab7a235d",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/224e31c535c241cd57b3fe0eddcb64369381a914"
        },
        "date": 1796592934824,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12069928,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9640056,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12070894,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2732905,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 880412,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 116984,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 313018,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 83349,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29915,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1208048,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 674486,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67783,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14570,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1216390,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2247073,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 786611,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 23977,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1307168,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 42112,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 654,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "77251c1de84d25fdc034201a89b176e26bd9cb90",
          "message": "perf(signal): reuse the encoded session length (#2206)",
          "timestamp": "2026-12-06T19:59:35-03:00",
          "tree_id": "12f10013711a8f3dc3a84977c253d169dfbc9c64",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/77251c1de84d25fdc034201a89b176e26bd9cb90"
        },
        "date": 1796598718045,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12070568,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9640504,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12070862,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2732905,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 880454,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 116984,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 313396,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 83349,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29915,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1208048,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 674577,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67783,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14479,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1216390,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2247073,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 786611,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 23977,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1307168,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 42112,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 654,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "739aea4db2f04971f4fdd6d65b0d458ed5fab8ba",
          "message": "perf(transport): reuse owned WebSocket payloads (#2207)",
          "timestamp": "2026-12-06T21:21:37-03:00",
          "tree_id": "bd812eb8d0d1ecceff656daa49d5640a3be9273d",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/739aea4db2f04971f4fdd6d65b0d458ed5fab8ba"
        },
        "date": 1796604460867,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12070440,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9640504,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12070894,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2732905,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 880454,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 116984,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 313396,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 83349,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29915,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1208048,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 674577,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67834,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14479,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1216390,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2247073,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 786611,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 23977,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1307168,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 42112,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 654,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "9f75022f8b906a997d326bad1a76b99e250d2071",
          "message": "perf(appstate)!: borrow downloaded snapshot records (#2208)",
          "timestamp": "2026-12-06T23:13:35-03:00",
          "tree_id": "306d5193ba572cd4f1b32d3af4c7c29f2b8641e4",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/9f75022f8b906a997d326bad1a76b99e250d2071"
        },
        "date": 1796610569106,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12084008,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9651960,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12083678,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2732303,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 877959,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 116984,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 313351,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87930,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29915,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1213136,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 674284,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67919,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14479,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1221958,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2246429,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 789761,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24196,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1307320,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 42141,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 654,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "d6e9860a79efd304d55cd2c9a1dea06cfe915529",
          "message": "feat(labels): add recoverable read for all persisted label definitions and memberships (#2212)",
          "timestamp": "2026-12-06T23:14:59-03:00",
          "tree_id": "10ea6acb0676c8a99d2175cd8debe3b295f093e6",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/d6e9860a79efd304d55cd2c9a1dea06cfe915529"
        },
        "date": 1796610655642,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12090664,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9654456,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12087910,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2732303,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 882137,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 116984,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 313351,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87930,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29915,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1213136,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 672678,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67834,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14479,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1221957,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2246429,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 790336,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24216,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1307320,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 42141,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 654,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "c163ae29bb80c3e063564aa8864852ced2d66196",
          "message": "perf(signal): scope the DM durability gate to its sessions (#2209)",
          "timestamp": "2026-12-06T23:42:09-03:00",
          "tree_id": "4039e71f4c00bd9eee4fc1c334ee35644cfa99e7",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/c163ae29bb80c3e063564aa8864852ced2d66196"
        },
        "date": 1796612028426,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12093096,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9656696,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12087942,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2732961,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 883633,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 116984,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 313351,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87930,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29915,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1213136,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 672587,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67919,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14485,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1222029,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2246429,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 790839,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24227,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1307749,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 42158,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 654,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "d92b5ae943159999e4bcbd98c5d91a3620bfa205",
          "message": "fix(test): wrap the labels snapshot fixture (#2215)",
          "timestamp": "2026-12-07T00:32:16-03:00",
          "tree_id": "fcd4fe6299e0cfacb3009697ff09679258ed8d3b",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/d92b5ae943159999e4bcbd98c5d91a3620bfa205"
        },
        "date": 1796615817836,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12093096,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9656696,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12087942,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2732961,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 883633,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 116984,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 313351,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87930,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29915,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1213136,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 672678,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67834,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14479,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1222029,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2246429,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 790839,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24227,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1307749,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 42158,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 654,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "6221c0b6f09dc714efb07341699acead31215775",
          "message": "perf(sqlite): use a single statement for one-session batches (#2211)",
          "timestamp": "2026-12-07T01:15:46-03:00",
          "tree_id": "5e04e1edb8104dee4b62e48e97ab18b8e1970f06",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/6221c0b6f09dc714efb07341699acead31215775"
        },
        "date": 1796617804508,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12079912,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9643832,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12075618,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2732961,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 883633,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 116984,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 313351,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87930,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29915,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1213136,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 660356,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67919,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14485,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1221385,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2246434,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 790839,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24227,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1307749,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 42158,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 654,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "1672dd256498ef30bef18cc4a835ad1bf9f124e3",
          "message": "feat(groups): add post-join group history sharing (#2213) (#2214)",
          "timestamp": "2026-12-07T08:26:05-03:00",
          "tree_id": "8e11485a1d3db7616c0a21c53c339ed56573c252",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/1672dd256498ef30bef18cc4a835ad1bf9f124e3"
        },
        "date": 1796643456190,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12106920,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9667768,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12105162,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2756504,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 885134,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 116984,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 312663,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87930,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 29915,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1213136,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 660362,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67919,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14479,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1220618,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2246506,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 790887,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24227,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1322279,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 42551,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 654,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "ee24a6712405d4c4b6c61b2f3df75831e4c3fb3f",
          "message": "refactor: tighten handshake and registration state transitions (#2218)",
          "timestamp": "2026-12-07T09:19:25-03:00",
          "tree_id": "fdf24822152245988fa9618ade058e96297d036d",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/ee24a6712405d4c4b6c61b2f3df75831e4c3fb3f"
        },
        "date": 1796646610925,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12113576,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9674488,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12109266,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2756547,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 887055,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117261,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 312663,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87718,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 35069,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1213136,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 660362,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67919,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14479,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1220049,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2246646,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 790801,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24228,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1321687,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 42563,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 654,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "051f90ad284d52b366aa56d729367f89c66c0b4d",
          "message": "fix(ci): resolve Cargo Deny advisories and stale allowances (#2219)",
          "timestamp": "2026-12-07T10:24:21-03:00",
          "tree_id": "537bd105ccc7e221fca8088171678ef58ed59500",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/051f90ad284d52b366aa56d729367f89c66c0b4d"
        },
        "date": 1796651515296,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12113960,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9674680,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12109210,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2756547,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 887055,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117261,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 312663,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87718,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 35069,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1213136,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 660481,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67920,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14479,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1220004,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2246790,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 790753,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24228,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1321663,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 42563,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 654,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "rajeh@reforward.dev",
            "name": "Rajeh Taher",
            "username": "purpshell"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "ed6a32d4b06ffcbad4ca0fd3e92cedfd573905d4",
          "message": "feat(voip): let WacoreVoipMediaBackend run on a host other than Client (#2217)\n\nCo-authored-by: João Lucas <jlucaso@hotmail.com>",
          "timestamp": "2026-12-07T12:12:17-03:00",
          "tree_id": "5db9f4f05f9a484bab89bcc8718de62762e249c8",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/ed6a32d4b06ffcbad4ca0fd3e92cedfd573905d4"
        },
        "date": 1796657300531,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12113960,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9674680,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12109210,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2756547,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 887055,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117261,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 312663,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87718,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 35069,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1213136,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 660396,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 68005,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14479,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1220004,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2246790,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 790753,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24228,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1321663,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 42563,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 654,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "66478725+LLawli@users.noreply.github.com",
            "name": "Leonardo Lucas",
            "username": "LLawli"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "ec6158a00c796c74263a79a75333fa9817bf0a64",
          "message": "fix(voip): start group video without the 1:1 upgrade handshake (#2221)",
          "timestamp": "2026-12-07T12:12:50-03:00",
          "tree_id": "a1184e26685e5412269957cbfb608bab87f95ef7",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/ec6158a00c796c74263a79a75333fa9817bf0a64"
        },
        "date": 1796657328012,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12113960,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9674680,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12109210,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2756547,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 887055,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117261,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 312663,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87718,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 35069,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1213136,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 660396,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 68005,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14479,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1220004,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2246790,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 790753,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24228,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1321663,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 42563,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 654,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "66478725+LLawli@users.noreply.github.com",
            "name": "Leonardo Lucas",
            "username": "LLawli"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "694e8185d12493f7f3d5f09082e647da8b0f91ec",
          "message": "fix(voip): read xtoken_id in a group update's relay endpoints (#2220)",
          "timestamp": "2026-12-07T12:43:29-03:00",
          "tree_id": "e0083fbb29e515c439bd081617aebeb96659ad03",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/694e8185d12493f7f3d5f09082e647da8b0f91ec"
        },
        "date": 1796658993946,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12113960,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9674744,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12109210,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2756547,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 887142,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117261,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 312663,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87718,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 35069,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1213136,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 660481,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67920,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14479,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1220004,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2246790,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 790821,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24228,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1321663,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 42563,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 654,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "d836cc55843dcca85c1b243a3dc665e3e64a4512",
          "message": "fix(voip): reconcile pending video on group promotion (#2222)",
          "timestamp": "2026-12-07T15:13:44-03:00",
          "tree_id": "4c6ba828c70f02dd81b4a8d27159faefd81f6d32",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/d836cc55843dcca85c1b243a3dc665e3e64a4512"
        },
        "date": 1796669198675,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12113960,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9674744,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12109210,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2756547,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 887142,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117261,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 312663,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87718,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 35069,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1213136,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 660396,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 68005,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14479,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1220004,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2246790,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 790821,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24228,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1321663,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 42563,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 654,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "rajeh@reforward.dev",
            "name": "Rajeh Taher",
            "username": "purpshell"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "97ff56ab67d8048bf5532493108ae0dacc75e2ba",
          "message": "fix(voip): do not ring an offer already marked is_call_ended (#2226)",
          "timestamp": "2026-12-07T16:31:36-03:00",
          "tree_id": "8693467b290087f744a435cf30fc133290da9951",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/97ff56ab67d8048bf5532493108ae0dacc75e2ba"
        },
        "date": 1796673510444,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12114344,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9675064,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12113306,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2756882,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 887142,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117261,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 312663,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87718,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 35069,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1213136,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 660396,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 68005,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14479,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1220004,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2246790,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 790975,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24230,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1321680,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 42563,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 654,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "rajeh@reforward.dev",
            "name": "Rajeh Taher",
            "username": "purpshell"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "db37ab431702309d7381055d06b3883e7008a9f0",
          "message": "feat(voip): let a host supply the audio codec factory (#2224)",
          "timestamp": "2026-12-07T17:05:58-03:00",
          "tree_id": "89f6d56470f2a17dca1539c4284a2118a7a4bca8",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/db37ab431702309d7381055d06b3883e7008a9f0"
        },
        "date": 1796674916478,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12114344,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9675064,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12113306,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2756882,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 887142,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117261,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 312663,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87718,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 35069,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1213136,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 660481,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67920,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14479,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1220004,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2246790,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 790975,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24230,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1321680,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 42563,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 654,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "rajeh@reforward.dev",
            "name": "Rajeh Taher",
            "username": "purpshell"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "b490e1eb4fa6662681242099cdd5fe2728faa7f7",
          "message": "fix(voip): accept and emit /voice/ audio call-link URLs (#2227)",
          "timestamp": "2026-12-07T19:56:06-03:00",
          "tree_id": "1b236527c923c3a3a4ea4eddcee82a0a24895aa5",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/b490e1eb4fa6662681242099cdd5fe2728faa7f7"
        },
        "date": 1796690162393,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12114344,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9675064,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12113306,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2756882,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 887142,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117261,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 312663,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87718,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 35069,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1213136,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 660396,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 68005,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14479,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1220004,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2246790,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 791042,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24231,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1321680,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 42563,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 654,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "rajeh@reforward.dev",
            "name": "Rajeh Taher",
            "username": "purpshell"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "29cfed710e48a0e979b8436ebe2a7783e2004e53",
          "message": "feat(voip): surface the peer's mute_v2 as CallEvent::PeerMuteChanged (#2231)",
          "timestamp": "2026-12-07T21:52:41-03:00",
          "tree_id": "19d265b1acf274dd8aaf29e2cbbe2cd8d8143bbf",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/29cfed710e48a0e979b8436ebe2a7783e2004e53"
        },
        "date": 1796694976589,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12114600,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9675384,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12113314,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2756886,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 887471,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117261,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 312663,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87718,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 35069,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1213136,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 660396,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 68005,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14479,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1219966,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2246790,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 791201,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24231,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1321692,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 42563,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 654,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "rajeh@reforward.dev",
            "name": "Rajeh Taher",
            "username": "purpshell"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "6678578a07baaebe20c531997a262300e54afda7",
          "message": "fix(voip): fall back to the relay token for the browser ICE ufrag (#2230)",
          "timestamp": "2026-12-07T21:53:06-03:00",
          "tree_id": "0a8aeca95b698008079521ca82af0170e7b425e3",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/6678578a07baaebe20c531997a262300e54afda7"
        },
        "date": 1796696046904,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12114600,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9675384,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12113314,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2756886,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 887471,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117261,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 312663,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87718,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 35069,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1213136,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 660396,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 68005,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14479,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1219966,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2246790,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 791201,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24231,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1321692,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 42563,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 654,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "rajeh@reforward.dev",
            "name": "Rajeh Taher",
            "username": "purpshell"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "2845070b2a2626319aceb4a14e52f38ebda2f75c",
          "message": "fix(voip): announce the caller's mute state once an outgoing call's media is up (#2232)",
          "timestamp": "2026-12-07T21:53:32-03:00",
          "tree_id": "7626d81d78df17db47779986cbeac03f2d96f119",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/2845070b2a2626319aceb4a14e52f38ebda2f75c"
        },
        "date": 1796696757889,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12114600,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9675384,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12113314,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2756886,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 887471,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117261,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 312663,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87718,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 35069,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1213136,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 660481,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67920,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14479,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1219966,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2246790,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 791201,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24231,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1321692,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 42563,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 654,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "rajeh@reforward.dev",
            "name": "Rajeh Taher",
            "username": "purpshell"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "3c7875effacf5bb2f584f55471f21f4dcb32b895",
          "message": "fix(voip): ring offers by queued seconds, not the offline flag (#2228)",
          "timestamp": "2026-12-07T21:53:52-03:00",
          "tree_id": "afc07850e53441ed1c09a786532a0c6e879e152e",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/3c7875effacf5bb2f584f55471f21f4dcb32b895"
        },
        "date": 1796698060648,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12114856,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9675576,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12113314,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2757070,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 887471,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117261,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 312663,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87718,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 35069,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1213136,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 660396,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 68005,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14479,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1219978,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2246790,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 791321,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24233,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1321737,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 42564,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 654,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "rajeh@reforward.dev",
            "name": "Rajeh Taher",
            "username": "purpshell"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "19cc6d9f96badb53396031f7fe0b07e55c9e7551",
          "message": "fix(voip): keep an incoming call ringing when a sibling device rejects it (#2225)",
          "timestamp": "2026-12-07T22:17:21-03:00",
          "tree_id": "f155f2ba4adab0490ff8a28d81cfb30171a1d93e",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/19cc6d9f96badb53396031f7fe0b07e55c9e7551"
        },
        "date": 1796698620231,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12114856,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9675576,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12113314,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2757070,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 887471,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117261,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 312663,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87718,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 35069,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1213136,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 660481,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67920,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14479,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1219978,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2246790,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 791321,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24233,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1321737,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 42564,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 654,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "49699333+dependabot[bot]@users.noreply.github.com",
            "name": "dependabot[bot]",
            "username": "dependabot[bot]"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "9071d678843875d20878e452a29e15f2df5e5b61",
          "message": "chore(deps): bump CodSpeedHQ/action from 5.8.0 to 5.8.1 in the actions group (#2237)\n\nSigned-off-by: dependabot[bot] <support@github.com>\nCo-authored-by: dependabot[bot] <49699333+dependabot[bot]@users.noreply.github.com>",
          "timestamp": "2026-12-07T22:17:34-03:00",
          "tree_id": "35b721d56e7efe20828d63f5f4d3a9f8f3be2130",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/9071d678843875d20878e452a29e15f2df5e5b61"
        },
        "date": 1796699016242,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12114856,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9675576,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12113314,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2757070,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 887471,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117261,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 312663,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87718,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 35069,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1213136,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 660481,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67920,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14479,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1219978,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2246790,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 791321,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24233,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1321737,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 42564,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 654,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "rajeh@reforward.dev",
            "name": "Rajeh Taher",
            "username": "purpshell"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "ec30606e790b56e357213901eab07a3e2ebf18f4",
          "message": "fix(voip): answer enc_rekey with receipts and ack group_update by type (#2229)",
          "timestamp": "2026-12-07T23:55:21-03:00",
          "tree_id": "34f8f3c102ed468d2301dea5db102bac490e2fce",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/ec30606e790b56e357213901eab07a3e2ebf18f4"
        },
        "date": 1796699453181,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12115112,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9675896,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12113314,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2757203,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 887635,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117261,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 312663,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87718,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 35069,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1213136,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 660481,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67920,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14479,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1219990,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2246790,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 791949,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24237,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1321726,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 42565,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 654,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "49699333+dependabot[bot]@users.noreply.github.com",
            "name": "dependabot[bot]",
            "username": "dependabot[bot]"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "947feeb5313d2187dc2fc49be42066dd6c0bb1d4",
          "message": "chore(deps): bump the cargo-major group with 5 updates (#2236)\n\nSigned-off-by: dependabot[bot] <support@github.com>\nCo-authored-by: dependabot[bot] <49699333+dependabot[bot]@users.noreply.github.com>\nCo-authored-by: João Lucas <55464917+jlucaso1@users.noreply.github.com>",
          "timestamp": "2026-12-08T01:12:00-03:00",
          "tree_id": "34e425e762888ea4c9bd6c5a95906349df20fe44",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/947feeb5313d2187dc2fc49be42066dd6c0bb1d4"
        },
        "date": 1796703959994,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12115112,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9675832,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12113306,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2757203,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 887635,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117261,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 312663,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87718,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 35069,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1213136,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 660396,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67919,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14479,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1219552,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2247272,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 791949,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24237,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1321726,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 42565,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 646,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "107017350+Salientekill@users.noreply.github.com",
            "name": "Salientekill",
            "username": "Salientekill"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "d950e60f3199533e59fcd8254912558ee6ca96c9",
          "message": "fix(prekeys): bootstrap an unknown account with the identity IQ, as WA Web does (#2234)\n\nCo-authored-by: Salientekill <Salientekill@users.noreply.github.com>\nCo-authored-by: João Lucas <jlucaso@hotmail.com>",
          "timestamp": "2026-12-08T09:28:35-03:00",
          "tree_id": "5a848784ccf0db3e429ff32cbb6f622055afb267",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/d950e60f3199533e59fcd8254912558ee6ca96c9"
        },
        "date": 1796735307169,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12129576,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9689528,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12125902,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2766892,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 891046,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117261,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 312663,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87718,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 35069,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1213136,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 660390,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67834,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14570,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1220071,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2247272,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 793218,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24267,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1323168,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 42625,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 646,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "49699333+dependabot[bot]@users.noreply.github.com",
            "name": "dependabot[bot]",
            "username": "dependabot[bot]"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "e5d59d2199ff8ae348229058a3a33517dcffd880",
          "message": "chore(deps): bump the cargo group with 9 updates (#2235)\n\nSigned-off-by: dependabot[bot] <support@github.com>\nCo-authored-by: dependabot[bot] <49699333+dependabot[bot]@users.noreply.github.com>\nCo-authored-by: João Lucas <55464917+jlucaso1@users.noreply.github.com>\nCo-authored-by: João Lucas <jlucaso@hotmail.com>",
          "timestamp": "2026-12-08T09:29:20-03:00",
          "tree_id": "1356601cd207a685049c9a9388065facdd76cf62",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/e5d59d2199ff8ae348229058a3a33517dcffd880"
        },
        "date": 1796735847787,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12143016,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9704312,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12142246,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2766867,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 891180,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117261,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 312663,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87718,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 35069,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1213136,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 672022,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67257,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14487,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1220135,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2250870,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 793406,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24271,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1323155,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 42625,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 649,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "rajeh@reforward.dev",
            "name": "Rajeh Taher",
            "username": "purpshell"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "8326f82e74699c84f927f8a7d5f7388881832b21",
          "message": "feat(voip): every call feature through the host-agnostic direct path (#2223)",
          "timestamp": "2026-12-08T11:30:42-03:00",
          "tree_id": "bcae6773b852c4bd124ede1bd892725d93ad440d",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/8326f82e74699c84f927f8a7d5f7388881832b21"
        },
        "date": 1796741574334,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12143144,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9704696,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12142198,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2767367,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 891115,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117261,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 312663,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87718,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 35069,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1213136,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 672113,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67172,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14481,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1220165,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2250870,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 794008,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24290,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1323311,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 42629,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 649,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "f94f5012904cbf09b5df88d9ebb18cd7ae146c12",
          "message": "fix: unbreak main CI — DTLS cert algorithm and ADV bootstrap fallback (#2239)",
          "timestamp": "2026-12-08T15:34:01-03:00",
          "tree_id": "87701f931032a45e9e0aefe55925bdc8df0b8755",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/f94f5012904cbf09b5df88d9ebb18cd7ae146c12"
        },
        "date": 1796755378999,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12145064,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9706424,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12142246,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2768920,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 891115,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117261,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 312663,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87718,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 35069,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1213136,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 672028,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67257,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14481,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1220318,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2250870,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 794008,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24290,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1323770,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 42636,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 649,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "f522d280cd32e1047951c1cf384f416ff13f364a",
          "message": "test(e2e): assert concurrent shutdown completion instead of a wall-clock budget (#2240)",
          "timestamp": "2026-12-08T18:27:31-03:00",
          "tree_id": "1a78c2c6c33001346bfde1174188040ddc0760ce",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/f522d280cd32e1047951c1cf384f416ff13f364a"
        },
        "date": 1796765811702,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12145064,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9706424,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12142246,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2768920,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 891115,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117261,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 312663,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87718,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 35069,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1213136,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 672022,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67257,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14487,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1220318,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2250870,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 794008,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24290,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1323770,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 42636,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 649,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "fd85f44e3f62ca9ddea4ad5ad98a884642e6d7f0",
          "message": "feat(chat-theme): support shared chat themes for everyone in a chat (#2238)",
          "timestamp": "2026-12-08T18:27:48-03:00",
          "tree_id": "94293a833e5ceea30b8c9411624374ce5a45e852",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/fd85f44e3f62ca9ddea4ad5ad98a884642e6d7f0"
        },
        "date": 1796765846007,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12150952,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9712056,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12146366,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2773293,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 892016,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117261,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 312663,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87718,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 35069,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1213136,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 672113,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67172,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14481,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1220628,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2250870,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 797082,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24357,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1325230,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 42655,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 649,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "12bc16893c60af077e8255fbac92e9bb624d0712",
          "message": "chore(ci): bump the bartender image for account identity answers (#2241)",
          "timestamp": "2026-12-08T18:27:15-03:00",
          "tree_id": "1ac53a6992338093bf09fc597833d8a7b58cdff7",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/12bc16893c60af077e8255fbac92e9bb624d0712"
        },
        "date": 1796765896552,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12145064,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9706424,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12142246,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2768920,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 891115,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117261,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 312663,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87718,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 35069,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1213136,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 672113,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67172,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14481,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1220318,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2250870,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 794008,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24290,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1323770,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 42636,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 649,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "104462006+Mynoush@users.noreply.github.com",
            "name": "Pedro Felipe Modesto Guisso",
            "username": "Mynoush"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "e996a8d4b89014df3aa8c2d5f97378aa5854ffc1",
          "message": "feat(bot): support Muse AI (WASA) root secrets and encrypted 1:1 messaging (#2204)\n\nCo-authored-by: João Lucas <jlucaso@hotmail.com>",
          "timestamp": "2026-12-08T21:48:34-03:00",
          "tree_id": "719a34199a5a7567cd6063613a7c797a8e07d26c",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/e996a8d4b89014df3aa8c2d5f97378aa5854ffc1"
        },
        "date": 1796777960694,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12281000,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9816952,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12276790,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2816357,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 894999,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117384,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 313421,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87622,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 35069,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1213136,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 709931,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67257,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14487,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1231357,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2259793,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 817349,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24796,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1340958,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 43109,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 649,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "32402214+yolkmonday@users.noreply.github.com",
            "name": "Ari Padrian",
            "username": "yolkmonday"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "c21dc3123bf5df12ef5688fcb7145f177b6b995a",
          "message": "feat(appstate): surface contact note edits as a typed event (#2242)\n\nCo-authored-by: João Lucas de Oliveira Lopes <jlucaso@hotmail.com>",
          "timestamp": "2026-12-08T23:04:06-03:00",
          "tree_id": "23a2d16fd441518b33f8a5de0f2d49a8dff68256",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/c21dc3123bf5df12ef5688fcb7145f177b6b995a"
        },
        "date": 1796784001632,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12282792,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9818616,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12280822,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2817965,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 894999,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117384,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 313421,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87622,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 35069,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1213136,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 709931,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67257,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14487,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1231435,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2259793,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 817362,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24797,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1341922,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 43127,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 649,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "107017350+Salientekill@users.noreply.github.com",
            "name": "Salientekill",
            "username": "Salientekill"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "3084b8a6b7bfe72301a6abc7b166e506dcb7d555",
          "message": "fix(send): un-mark SKDM recipients and drop group metadata on a 420/421 group ack (#2243)\n\nCo-authored-by: Salientekill <Salientekill@users.noreply.github.com>",
          "timestamp": "2026-12-08T23:44:01-03:00",
          "tree_id": "cb944ca31cacbbd662f94a303e3a89b5002bc812",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/3084b8a6b7bfe72301a6abc7b166e506dcb7d555"
        },
        "date": 1796784931841,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12287912,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9823480,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12285038,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2821667,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 894999,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117384,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 313421,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87622,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 35069,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1213136,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 710022,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67172,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14481,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1232559,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2259793,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 817362,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24797,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1342668,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 43137,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 649,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "107017350+Salientekill@users.noreply.github.com",
            "name": "Salientekill",
            "username": "Salientekill"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "bc8eb226743c9bd649793b3d0b44c265e705d2fe",
          "message": "fix(scheduled): roll back a 420/421-rejected unschedule like any group send (#2245)\n\nCo-authored-by: Salientekill <Salientekill@users.noreply.github.com>",
          "timestamp": "2026-12-09T10:41:26-03:00",
          "tree_id": "a6f64224fa22becefe1cbb040a7083a34b04dce9",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/bc8eb226743c9bd649793b3d0b44c265e705d2fe"
        },
        "date": 1796824333609,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12288168,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9823672,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12285038,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2821824,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 894999,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117384,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 313421,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87622,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 35069,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1213136,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 709931,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67257,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14487,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1232559,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2259793,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 817362,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24797,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1342707,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 43140,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 649,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "107017350+Salientekill@users.noreply.github.com",
            "name": "Salientekill",
            "username": "Salientekill"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "8d17998a49e08ffbc3d7ff24ba0df88819928572",
          "message": "fix(groups): keep a blob an invalidation failed to delete out of the phash (#2246)\n\nCo-authored-by: Salientekill <Salientekill@users.noreply.github.com>",
          "timestamp": "2026-12-09T10:41:45-03:00",
          "tree_id": "bb81539e626d8676ff20e6210be6ada9c070ea07",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/8d17998a49e08ffbc3d7ff24ba0df88819928572"
        },
        "date": 1796824535972,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12293288,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9828472,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12289206,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2825995,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 894999,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117384,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 313421,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87622,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 35069,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1213136,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 709931,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67172,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14572,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1232559,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2260370,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 817362,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24797,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1344194,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 43204,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 649,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "3843146a05ea7e183efdc3d861d54716a30d0aec",
          "message": "fix(groups): recover cold members whose primary bootstrap was refused (#2251)",
          "timestamp": "2026-12-09T13:35:59-03:00",
          "tree_id": "4c4267bf8fa5aaa2dead445b3bb8feafe25ed299",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/3843146a05ea7e183efdc3d861d54716a30d0aec"
        },
        "date": 1796834978544,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12328104,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9861112,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12326402,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2845449,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 894692,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117384,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 313421,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87622,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 35069,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1213136,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 710022,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67172,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14481,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1241868,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2264409,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 817362,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24797,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1352204,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 43502,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 649,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "90243f5c30e8a7dfb241bded33d0fdaa81789d5a",
          "message": "fix(send): fail typed when a PN recipient has no LID and no session (#2249)",
          "timestamp": "2026-12-09T13:36:20-03:00",
          "tree_id": "36329a8836c824c69abf72d60c41c1f452ac0745",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/90243f5c30e8a7dfb241bded33d0fdaa81789d5a"
        },
        "date": 1796835638906,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12330664,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9863480,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12326370,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2847073,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 895243,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117384,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 313421,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87622,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 35069,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1213136,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 709937,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67257,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14481,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1242072,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2264409,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 817408,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24797,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1352755,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 43509,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 649,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "e194e9b110c836c849c0b22a605b0755d2fc2632",
          "message": "fix(scheduled): repair a group unschedule on phash mismatch and detach its ack settler (#2250)",
          "timestamp": "2026-12-09T13:53:52-03:00",
          "tree_id": "4e017d84ef073bab812137afb4d383f63d34422e",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/e194e9b110c836c849c0b22a605b0755d2fc2632"
        },
        "date": 1796835927988,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12331304,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9864248,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12326386,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2847544,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 895243,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117384,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 313421,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87622,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 35069,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1213136,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 709931,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67257,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14487,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1242285,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2264505,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 817408,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24797,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1355398,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 43608,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 649,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "29ac459e06cabb8f50ae2f947e510b8f3d69c63a",
          "message": "fix(scheduled): repair a DM unschedule on phash mismatch with its scheduled meta (#2253)",
          "timestamp": "2026-12-09T15:58:45-03:00",
          "tree_id": "918e291a6d305dc56959ec2b0fb979d4d8086217",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/29ac459e06cabb8f50ae2f947e510b8f3d69c63a"
        },
        "date": 1796843304589,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12331304,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 9864248,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12326386,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2847562,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 895243,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117384,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 313421,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87622,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 35069,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1213136,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 709931,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67172,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14572,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1242285,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2264505,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 817408,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24797,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1355565,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 43610,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 649,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "rajeh@reforward.dev",
            "name": "Rajeh Taher",
            "username": "purpshell"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "b79c2830dae131db42be77526142c78b0253bdb2",
          "message": "feat: PQXDH (Kyber-1024) 1:1 Signal sessions (#2197)\n\nCo-authored-by: João Lucas <jlucaso@hotmail.com>",
          "timestamp": "2026-12-10T15:55:14-03:00",
          "tree_id": "566bb5e619763d0153c3eb7babbfcfae194d8fd4",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/b79c2830dae131db42be77526142c78b0253bdb2"
        },
        "date": 1796929624015,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 13139880,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10609848,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 13138198,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2948737,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 945335,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117384,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 345885,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87622,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 35069,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1213136,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 779625,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67254,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14481,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1301016,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2696706,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 827810,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 25130,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1401115,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 44886,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 669,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "120437417+Irithell@users.noreply.github.com",
            "name": "Irithell",
            "username": "Irithell"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "9242aad91cd272d3627519fb21b09135c73bf8bf",
          "message": "fix(voip): accept a group relay endpoint without auth_token_id (#2260)",
          "timestamp": "2026-12-10T17:18:04-03:00",
          "tree_id": "5fde381b5a576d369282083366a03af0b18b571e",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/9242aad91cd272d3627519fb21b09135c73bf8bf"
        },
        "date": 1796934732442,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 13139880,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10609848,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 13138198,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2948737,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 945350,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117384,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 345885,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87622,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 35069,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1213136,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 779534,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67339,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14487,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1301016,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2696706,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 827834,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 25130,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1401115,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 44886,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 669,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "101450983+Cees-Kettenis@users.noreply.github.com",
            "name": "Cees-Kettenis",
            "username": "Cees-Kettenis"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "2bf8c39cb7ad334987c8b7b054d6cbd4f4290d75",
          "message": "Include thread metadata when sending encrypted group comments (#2255)\n\nCo-authored-by: Cornelis Kettenis <cornelis@sig.com.my>",
          "timestamp": "2026-12-10T17:18:20-03:00",
          "tree_id": "13241cd578fa71d7d8058c30e01e1e6e652b5e1a",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/2bf8c39cb7ad334987c8b7b054d6cbd4f4290d75"
        },
        "date": 1796935128584,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 13144232,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10614072,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 13142342,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2952677,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 945350,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117384,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 345885,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87622,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 35069,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1213136,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 779625,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67254,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14481,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1301257,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2696706,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 827834,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 25130,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1402153,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 44915,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 669,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "aureliorezendecosta@hotmail.com",
            "name": "Aurelio Rezende Costa",
            "username": "Arc2014"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "e5e92199132ae6bc8302df253c75402f56c9a370",
          "message": "feat(receive): make transport ACK queue limits configurable (#2259)\n\nCo-authored-by: Arc2014 <7935850+Arc2014@users.noreply.github.com>",
          "timestamp": "2026-12-10T17:30:24-03:00",
          "tree_id": "b494249d250e2bf710b59274dee1e33e5d0d783a",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/e5e92199132ae6bc8302df253c75402f56c9a370"
        },
        "date": 1796936816715,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 13145512,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10615032,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 13142402,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2953465,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 945350,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117384,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 345873,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87622,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 35069,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1213136,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 779534,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67339,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14487,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1301393,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2696722,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 827834,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 25130,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1402737,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 44940,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 669,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "c45405cd633c1c6700238699189ccaea70dc0f17",
          "message": "fix(signal): harden prekey session selection (#2262)",
          "timestamp": "2026-12-10T19:25:50-03:00",
          "tree_id": "fbd2ac6519271a4d91a8353a6938a9f3a96c1600",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/c45405cd633c1c6700238699189ccaea70dc0f17"
        },
        "date": 1796943503219,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 13149864,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10619192,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 13146522,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2953465,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 945350,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117384,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 349833,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87622,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 35069,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1213136,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 779534,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67339,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14487,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1301585,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2696722,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 827834,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 25130,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1402695,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 44940,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 669,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "5ea4a95446b57ddb5cae2cdf439f099dbf145df4",
          "message": "fix(prekeys): bootstrap a refused PN primary under its trusted LID alias (#2264)",
          "timestamp": "2026-12-10T19:26:31-03:00",
          "tree_id": "020c7153abf576c0c442f681cfffdb3403484b54",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/5ea4a95446b57ddb5cae2cdf439f099dbf145df4"
        },
        "date": 1796943812998,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 13156136,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10625016,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 13154842,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2958581,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 945350,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117384,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 349833,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87622,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 35069,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1213136,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 779540,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67339,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14481,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1302239,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2696722,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 827834,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 25130,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1403612,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 44960,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 669,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "70fd9c61d1caabebb55ebb62a09fb43af7546d93",
          "message": "fix(groups): publish and mark only untouched members on a topology race (#2263)",
          "timestamp": "2026-12-10T20:23:04-03:00",
          "tree_id": "85cc438b2e740ed9c6b6e2e2eb8a33cb21dc0360",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/70fd9c61d1caabebb55ebb62a09fb43af7546d93"
        },
        "date": 1796945513729,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 13189672,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10655864,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 13187750,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2975298,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 945350,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117384,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 349833,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87622,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 35069,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1213136,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 779625,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67254,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14481,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1315989,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2696851,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 827834,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 25130,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1417159,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 45437,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 669,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "2a26b05c0274f82dc914e4b50f63f0607652911d",
          "message": "perf(prekeys): batch cold identity queries before a group refresh (#2266)",
          "timestamp": "2026-12-10T22:48:34-03:00",
          "tree_id": "96ec676008042ef0fdb945eb828637e02ebb11e4",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/2a26b05c0274f82dc914e4b50f63f0607652911d"
        },
        "date": 1796956016261,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 13207592,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10672504,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 13204326,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2987623,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 945350,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117384,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 349833,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87622,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 35069,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1213136,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 779625,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67254,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14481,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1318902,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2698148,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 827834,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 25130,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1424318,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 45680,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 669,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "rubas@users.noreply.github.com",
            "name": "Rubas",
            "username": "rubas"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "8a99059f475c55ba1de3283b6ea1f05e647a2096",
          "message": "fix(send): rotate own sender key when recording SKDM delivery status fails (#2261)\n\nCo-authored-by: Dominic Rubas <1042243+rubas@users.noreply.github.com>\nCo-authored-by: João Lucas <jlucaso@hotmail.com>",
          "timestamp": "2026-12-11T00:42:47-03:00",
          "tree_id": "68c287a4eea44548395e8bf87a3d3c8f135ac817",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/8a99059f475c55ba1de3283b6ea1f05e647a2096"
        },
        "date": 1796961210255,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 13219368,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10683960,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 13216782,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2993725,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 943016,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117384,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 355518,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87622,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 35069,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1213136,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 779534,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67254,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14572,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1320857,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2698148,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 827973,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 25130,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1426242,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 45730,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 669,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "rajeh@reforward.dev",
            "name": "Rajeh Taher",
            "username": "purpshell"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "cb80dfcd8b8c7694850c0b2e4998b89697a47378",
          "message": "feat(noise): add post-quantum Noise (XXkem-FS, IKkem-FS, XXkem-FSfallback) (#2254)\n\nCo-authored-by: João Lucas <jlucaso@hotmail.com>",
          "timestamp": "2026-12-11T00:43:24-03:00",
          "tree_id": "041185899c00b3ca6ee43259a9a0012549a7e611",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/cb80dfcd8b8c7694850c0b2e4998b89697a47378"
        },
        "date": 1796961304332,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 13221032,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10685432,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 13220862,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2994242,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 943016,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117384,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 353206,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87622,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 36100,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1213136,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 779534,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67425,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14487,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1321552,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2699556,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 827973,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 25130,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1426242,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 45730,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 669,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "8896d130600a60dfae25a455e559e46c31358f24",
          "message": "fix(voip): route an ended offer by its terminate_reason (#2269)",
          "timestamp": "2026-12-11T07:08:20-03:00",
          "tree_id": "9051f764920605fcc7705c899793d2c2008b6251",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/8896d130600a60dfae25a455e559e46c31358f24"
        },
        "date": 1796984534077,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 13221928,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10686328,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 13220886,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2994830,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 943305,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117384,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 353206,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87622,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 36100,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1213136,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 779534,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67425,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14487,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1321585,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2699556,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 828218,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 25133,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1426323,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 45732,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 669,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "3f8915e8f932abdb2c62f95f154acade06436e85",
          "message": "fix(prekeys): consume parked batch identities per-account, before the bundle IQ (#2270)",
          "timestamp": "2026-12-11T08:22:40-03:00",
          "tree_id": "c7727d0f9408066ce6e2b0b7003217204dd5ee80",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/3f8915e8f932abdb2c62f95f154acade06436e85"
        },
        "date": 1796988821616,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 13223592,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10687800,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 13220906,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2994430,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 943966,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117384,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 353206,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87622,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 36100,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1213077,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 779534,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67340,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14572,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1322792,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2699556,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 828218,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 25133,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1427432,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 45762,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 669,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "158df34744890b6fbef723ef0874bd27211c1c98",
          "message": "fix(connection): close the zombie-connection cluster (#2271)",
          "timestamp": "2026-12-11T14:23:27-03:00",
          "tree_id": "2efff04fed974a728d0c32e35983b9227d7da9b6",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/158df34744890b6fbef723ef0874bd27211c1c98"
        },
        "date": 1797010387207,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 13229352,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10693304,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 13229074,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2999185,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 944120,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117384,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 353206,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87622,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 36149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1213077,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 779534,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67340,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14572,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1323071,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2699839,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 828470,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 25146,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1428352,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 45808,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 669,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "da9df63303e63b41dfc449acda3c9200e0f9e5ba",
          "message": "fix(send): mark status SKDM on ack and fail sends an unkeyed primary cannot decrypt (#2273)",
          "timestamp": "2026-12-11T18:39:01-03:00",
          "tree_id": "67a93b4f56a4e2bf7dd300709cceb439db8f4b8a",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/da9df63303e63b41dfc449acda3c9200e0f9e5ba"
        },
        "date": 1797026267722,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 13234088,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10696696,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 13233298,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 3001530,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 945183,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117384,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 353206,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87622,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 36149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1213077,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 779534,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67425,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14487,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1324295,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2698568,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 828775,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 25151,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1429772,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 45847,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 669,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "6d1ac02a4965438bd368fcbfef3ff17b31662091",
          "message": "fix(retry): count parsing, receipt coalescing, and rate cap before repair (#2274)",
          "timestamp": "2026-12-11T21:59:59-03:00",
          "tree_id": "17cb2dd53c2fddf4fd4e6a908630259e60ac98a0",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/6d1ac02a4965438bd368fcbfef3ff17b31662091"
        },
        "date": 1797042183289,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 13244584,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10706808,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 13241474,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 3012883,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 944775,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117322,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 353206,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87622,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 36149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1213077,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 779534,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67340,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14572,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1322646,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2699350,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 829100,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 25156,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1432359,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 45884,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 669,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "985ad9dc1009af59da31c329ec31e063d7b2a4aa",
          "message": "perf(proto): compact sparse message encoding (#2277)",
          "timestamp": "2026-12-11T22:00:23-03:00",
          "tree_id": "01d40faa65726d14e6848bb4903d8475ffe57463",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/985ad9dc1009af59da31c329ec31e063d7b2a4aa"
        },
        "date": 1797042784240,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 13193128,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10652216,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 13192298,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 3012883,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 944775,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117322,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 353206,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87622,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 36149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1158251,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 779534,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67425,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14487,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1322646,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2699350,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 829100,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 25156,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1432359,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 45884,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 669,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "f79fd2a984b78319df82efa3af806975e7992901",
          "message": "perf(receive): defer drain work until the chat worker holds all permits (#2278)",
          "timestamp": "2026-12-11T22:00:54-03:00",
          "tree_id": "44aad527c6dd0bec4ff5508159f9f22d139d90b4",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/f79fd2a984b78319df82efa3af806975e7992901"
        },
        "date": 1797043522424,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 13192744,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10651832,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 13192338,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 3012692,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 944775,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117322,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 353206,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87622,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 36149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1158251,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 779534,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67340,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14572,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1322418,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2699350,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 829100,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 25156,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1432360,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 45886,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 669,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "9fc2bacd46639cfa0d129230d005f58a692da4ef",
          "message": "perf(signal): halve temporary tables for prepared AVX2 verification (#2279)",
          "timestamp": "2026-12-11T22:01:25-03:00",
          "tree_id": "af7195a16b8f32403aa17b86949240ef145c181c",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/9fc2bacd46639cfa0d129230d005f58a692da4ef"
        },
        "date": 1797043898851,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 13191720,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10650808,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 13192338,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 3012692,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 944775,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117322,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 352201,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87622,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 36149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1158251,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 779534,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67425,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14487,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1322418,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2699350,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 829100,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 25156,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1432360,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 45886,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 669,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "e2490efb4a6e3ae8a912f786b034c85892162f54",
          "message": "perf(sqlite): share pending message keys across retries and batches (#2280)",
          "timestamp": "2026-12-11T22:01:52-03:00",
          "tree_id": "2b66189792ae2499e4f5b46bc09a261d5488e0af",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/e2490efb4a6e3ae8a912f786b034c85892162f54"
        },
        "date": 1797044299974,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 13190440,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10649848,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 13188262,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 3012692,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 944775,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117322,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 352201,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87622,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 36149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1158251,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 778821,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67340,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14481,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1322295,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2699319,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 829100,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 25156,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1432360,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 45886,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 669,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "1ec3f8a2b135d2e477cd3913a5c8c22c39323b9c",
          "message": "perf(client): share Signal flush code across shutdown callers (#2281)",
          "timestamp": "2026-12-11T22:03:29-03:00",
          "tree_id": "f503ee6284e39ab8ea3698cc541ea3161ae602ab",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/1ec3f8a2b135d2e477cd3913a5c8c22c39323b9c"
        },
        "date": 1797045016965,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 13160872,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10621368,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 13159582,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2996824,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 920805,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117421,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 352201,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87622,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 36149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1158251,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 778730,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67425,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14487,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1321367,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2711581,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 829100,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 25156,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1432412,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 45893,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 669,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "368c96399dbb401a8cc92960031f44910be7db9b",
          "message": "bench(integration): stabilize TLS and App State work in connect_to_ready (#2282)",
          "timestamp": "2026-12-11T22:03:47-03:00",
          "tree_id": "19fa71a66063d969f6148748d642eaedfbb692c6",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/368c96399dbb401a8cc92960031f44910be7db9b"
        },
        "date": 1797046048802,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 13160872,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10621368,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 13159582,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2996824,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 920805,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117421,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 352201,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87622,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 36149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1158251,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 778821,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67340,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14481,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1321367,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2711581,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 829100,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 25156,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1432412,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 45893,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 669,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "234504f6229b1556e3ab47f5bcc8d1371a1c48eb",
          "message": "perf(send): shrink DM and group send futures (#2276)",
          "timestamp": "2026-12-12T00:46:01-03:00",
          "tree_id": "cf5532a430a5bb0a45a73fb513e4645c18edbeff",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/234504f6229b1556e3ab47f5bcc8d1371a1c48eb"
        },
        "date": 1797065162116,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 13157416,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10618104,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 13155406,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2978772,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 920805,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117421,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 352201,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87622,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 36149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1158251,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 778730,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67425,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14487,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1336182,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2711581,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 829100,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 25156,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1432132,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 45880,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 669,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "3bb3e58e3f0c937d085c57c8e0dd0b8333db3d21",
          "message": "perf(signal): reuse signed ML-KEM public keys for prekey uploads (#2284)",
          "timestamp": "2026-12-12T00:46:52-03:00",
          "tree_id": "b31f35e42fc9250476372082e2ed885469f1bae4",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/3bb3e58e3f0c937d085c57c8e0dd0b8333db3d21"
        },
        "date": 1797069314481,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 13153832,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10614840,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 13151254,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2975361,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 926796,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117421,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 351051,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87622,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 36149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1158251,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 778821,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67340,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14481,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1331446,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2711581,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 829100,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 25156,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1430838,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 45807,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 669,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "ea45ae8ee3b3aeaa1fdf63bc73607e5ff24fc772",
          "message": "perf(signal): combine complementary AVX2 lanes in point doubling (#2285)",
          "timestamp": "2026-12-12T01:42:51-03:00",
          "tree_id": "caab92ec307364ef79b8f763af928ec26778fde8",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/ea45ae8ee3b3aeaa1fdf63bc73607e5ff24fc772"
        },
        "date": 1797070366041,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 13153576,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10614584,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 13151254,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2975361,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 926796,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117421,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 350775,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87622,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 36149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1158251,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 778730,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67425,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14487,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1331446,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2711581,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 829100,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 25156,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1430838,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 45807,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 669,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "847f4ca2cbc899eed3d5c52709e8317a296034ec",
          "message": "perf(signal): use RustCrypto for portable x86-64 ML-KEM-1024 (#2286)",
          "timestamp": "2026-12-12T01:43:55-03:00",
          "tree_id": "1107117035d56d5b4c1738ec0a668356531ef7e4",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/847f4ca2cbc899eed3d5c52709e8317a296034ec"
        },
        "date": 1797071005548,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12922024,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10381944,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12921882,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2975262,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 924399,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117421,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 359073,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87569,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 36149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1158251,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 778730,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67425,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14487,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1332275,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2472290,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 829100,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 25162,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1430830,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 45815,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 676,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "0d5295eb89b546e68927166ec0c96aa0fc873ae6",
          "message": "perf(client): avoid storing tracked flush futures twice (#2287)",
          "timestamp": "2026-12-12T02:22:47-03:00",
          "tree_id": "e02ba9ae6847446c53cc90c953a0fde976dd8899",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/0d5295eb89b546e68927166ec0c96aa0fc873ae6"
        },
        "date": 1797077344970,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12918440,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10378552,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12917754,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2950385,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 924399,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117421,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 359073,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87569,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 36149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1158251,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 778730,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67425,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14487,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1329745,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2496285,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 829100,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 25162,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1431350,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 45895,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 676,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "936766e13e60995e57dc12e36d203b902b537465",
          "message": "perf(groups): share batch IQ construction and response classification (#2288)",
          "timestamp": "2026-12-12T02:23:30-03:00",
          "tree_id": "76f2add5889bd1cc32f03644f5e1ea5dbd824d34",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/936766e13e60995e57dc12e36d203b902b537465"
        },
        "date": 1797078769052,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12918440,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10378552,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12917754,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2950385,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 924399,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117421,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 359073,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87569,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 36149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1158251,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 778730,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67425,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14487,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1329745,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2496285,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 829806,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 25224,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1431350,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 45895,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 676,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "6ecd87aee18b93dda2cff843a9dd0c9f9154c0e5",
          "message": "perf(sqlite): merge received tc tokens in a single upsert (#2289)",
          "timestamp": "2026-12-12T02:29:47-03:00",
          "tree_id": "54ef30c4842a8c5f0a2ca3a3bf3a6d1f2edffe2d",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/6ecd87aee18b93dda2cff843a9dd0c9f9154c0e5"
        },
        "date": 1797082401477,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12916520,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10373688,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12913374,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2950385,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 924399,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117421,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 359073,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87569,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 36149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1158251,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 773891,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67425,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14487,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1329729,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2496285,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 829806,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 25224,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1431350,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 45895,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 676,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "7ff67bb71fe3a866918d6caf1fa8fa069bcccb33",
          "message": "perf(sqlite): bind message secret batches directly from borrowed rows (#2290)",
          "timestamp": "2026-12-12T08:04:58-03:00",
          "tree_id": "3f54c42042fab9d382ebb67366facdd08c976b77",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/7ff67bb71fe3a866918d6caf1fa8fa069bcccb33"
        },
        "date": 1797085525802,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12904616,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10367544,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12901030,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2950385,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 924399,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117421,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 359073,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87569,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 36149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1158251,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 767841,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67340,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14481,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1329729,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2496285,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 829806,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 25224,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1431350,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 45895,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 676,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "f4b9af1666c0ab8b8266abfe56af1933ddc1abe3",
          "message": "perf(prekeys): persist cold group identities in batch writes (#2275)",
          "timestamp": "2026-12-12T08:05:44-03:00",
          "tree_id": "fb696cb2a854ef93636b04c91529d179c948c929",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/f4b9af1666c0ab8b8266abfe56af1933ddc1abe3"
        },
        "date": 1797085868266,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12941736,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10398776,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12942482,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2976102,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 925181,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117421,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 359073,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87569,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 36149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1158251,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 767841,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67340,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14481,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1334220,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2496323,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 831281,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 25280,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1440159,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 46187,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 676,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "3d77fe0b7c9c0224b70e3d2865d2580932cf75e4",
          "message": "perf(receive): skip producer tracking without an inbound journal (#2291)",
          "timestamp": "2026-12-12T08:06:30-03:00",
          "tree_id": "313af627024553df59f805147efd6dbf6d4974d7",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/3d77fe0b7c9c0224b70e3d2865d2580932cf75e4"
        },
        "date": 1797086155751,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12941864,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10398776,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12942482,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2975361,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 925181,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117421,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 359073,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87569,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 36149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1158251,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 767756,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67425,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14481,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1334830,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2496421,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 831281,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 25280,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1440174,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 46189,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 676,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "375cc3736b0dc8e894a6a9d2e74907fbd6867eca",
          "message": "refactor(receive): share PN to LID migration retries across session errors (#2297)",
          "timestamp": "2026-12-12T08:06:56-03:00",
          "tree_id": "ea0b1a496932e4977bb718e89c2e6eb4a282c38d",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/375cc3736b0dc8e894a6a9d2e74907fbd6867eca"
        },
        "date": 1797086417849,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12939688,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10396728,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12938410,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2973787,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 925181,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117421,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 359073,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87569,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 36149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1158251,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 767841,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67340,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14481,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1334373,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2496421,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 831281,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 25280,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1439684,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 46181,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 676,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "d4b0f54391172e7f3841ccef27103bedba66177e",
          "message": "refactor(groups): share participant updates for add and promote notifications (#2298)",
          "timestamp": "2026-12-12T08:07:32-03:00",
          "tree_id": "77d1bf31c7f25f9bb6fdaa04b24fc514432c70b2",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/d4b0f54391172e7f3841ccef27103bedba66177e"
        },
        "date": 1797086707824,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12935976,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10393080,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12934266,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2970191,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 925265,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117421,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 359073,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87569,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 36149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1158251,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 767841,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67340,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14481,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1334236,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2496421,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 831281,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 25280,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1438831,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 46170,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 676,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "c686193384b2cf412fca9d49856f93d1bdf46b2f",
          "message": "refactor(media): share download limits and cancellation across retries (#2299)",
          "timestamp": "2026-12-12T08:08:08-03:00",
          "tree_id": "60bc6613a47de7bf0df52d2bb89e0ba396925822",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/c686193384b2cf412fca9d49856f93d1bdf46b2f"
        },
        "date": 1797087661730,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12935464,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10392632,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12934234,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2969848,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 925265,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117421,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 359073,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87569,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 36149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1158251,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 767841,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67340,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14481,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1334144,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2496421,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 831281,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 25280,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1438918,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 46170,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 676,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "0425f69e001e6f3572824e8f8b10d162362c0aea",
          "message": "perf(lifecycle): compact the shutdown backlog only once (#2292)",
          "timestamp": "2026-12-12T08:08:52-03:00",
          "tree_id": "5d8a03de9b207fcd3c2ad0a6cbe7be992ca4d0d1",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/0425f69e001e6f3572824e8f8b10d162362c0aea"
        },
        "date": 1797089590868,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12935464,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10392632,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12934234,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2969848,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 925265,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117421,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 359073,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87569,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 36149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1158251,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 767841,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67340,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14481,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1334144,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2496421,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 831281,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 25280,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1438918,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 46170,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 676,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "87d015139733c79ebf021314dc763082122f09c7",
          "message": "perf(usync): avoid scanning every group device for each missing user (#2300)",
          "timestamp": "2026-12-12T08:09:22-03:00",
          "tree_id": "5c9820a63260df526b1ac63eca2403b7f28f482b",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/87d015139733c79ebf021314dc763082122f09c7"
        },
        "date": 1797089596012,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12925992,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10383416,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12926078,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2971392,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 925265,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117421,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 359073,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87569,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 36149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1158251,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 767750,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67425,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14487,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1322474,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2497294,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 831281,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 25280,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1438153,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 46142,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 676,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "ef1c8f9a439ca36db613262e1ba91dc8fffc9214",
          "message": "perf(proto): skip redundant nested merge wrappers in unoptimized builds (#2295)",
          "timestamp": "2026-12-12T08:09:57-03:00",
          "tree_id": "3ba7a661238798049f186273fa28e9e86b2e156b",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/ef1c8f9a439ca36db613262e1ba91dc8fffc9214"
        },
        "date": 1797090430602,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12925992,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10383416,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12926078,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2971392,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 925265,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117421,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 359073,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87569,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 36149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1158251,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 767841,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67340,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14481,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1322474,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2497294,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 831281,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 25280,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1438153,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 46142,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 676,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "55012dc95929fc772775bfea40f3fb5737227378",
          "message": "perf(groups): build history upload retry tokens only on failure (#2293)",
          "timestamp": "2026-12-12T08:10:35-03:00",
          "tree_id": "1f3f64323b7ebb19ee11447fbc28effd8825d613",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/55012dc95929fc772775bfea40f3fb5737227378"
        },
        "date": 1797090637574,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12925992,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10383416,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12926078,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2971392,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 925265,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117421,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 359073,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87569,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 36149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1158251,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 767841,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67340,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14481,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1322474,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2497294,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 831281,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 25280,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1438032,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 46142,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 676,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "cb26dd74af924027f4b661650cb6859dcb76220a",
          "message": "refactor(appstate): share command filtering and sanitization across loggers (#2296)",
          "timestamp": "2026-12-12T08:11:12-03:00",
          "tree_id": "94c5601fa78a04ca2eecdefb998631ebd75d1d0a",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/cb26dd74af924027f4b661650cb6859dcb76220a"
        },
        "date": 1797091205879,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12922152,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10379448,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12921990,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2968008,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 925265,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117421,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 359073,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87026,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 36149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1158251,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 767841,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67340,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14481,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1322474,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2497294,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 831281,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 25280,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1437322,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 46139,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 676,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "0ac6bbe52514e633a29ca93d13f11402c7f08534",
          "message": "refactor(voip): share video state stanza construction across call transitions (#2303)",
          "timestamp": "2026-12-12T08:12:02-03:00",
          "tree_id": "26d4d1e661dadff7ea7d4058c6220a9282f2c0aa",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/0ac6bbe52514e633a29ca93d13f11402c7f08534"
        },
        "date": 1797091649732,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12922152,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10379448,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12921990,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2968008,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 925265,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117421,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 359073,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87026,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 36149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1158251,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 767750,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67425,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14487,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1322474,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2497294,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 831281,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 25280,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1437322,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 46139,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 676,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "a1f79201469d5babe4acece9b141a8c96c98cc3a",
          "message": "docs(build): document smaller development builds for contributors (#2294)",
          "timestamp": "2026-12-12T08:12:41-03:00",
          "tree_id": "f9ab388ebde30c45ba9ec77bf8cd75a4e3236a4e",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/a1f79201469d5babe4acece9b141a8c96c98cc3a"
        },
        "date": 1797092743823,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12922152,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10379448,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12921990,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2968008,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 925265,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117421,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 359073,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87026,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 36149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1158251,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 767841,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67340,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14481,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1322474,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2497294,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 831281,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 25280,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1437322,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 46139,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 676,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "7a4524cb901124adc8eaf3e40eed35c16cae9abe",
          "message": "perf(messages): defer plaintext view decoders in debug builds (#2302)",
          "timestamp": "2026-12-12T08:13:43-03:00",
          "tree_id": "3086e76699f1e12ec8dcaf33cbbd4b72382fe0e8",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/7a4524cb901124adc8eaf3e40eed35c16cae9abe"
        },
        "date": 1797093003057,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12922152,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10379448,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12921990,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2968008,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 925265,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117421,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 359073,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87026,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 36149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1158251,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 767841,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67340,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14481,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1322474,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2497294,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 831281,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 25280,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1437322,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 46139,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 676,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "6caee149d4065da0cd5fcccdd84f4a8f0059a2d4",
          "message": "perf(send): share prepared Signal addresses across encryption tasks (#2304)",
          "timestamp": "2026-12-12T08:14:20-03:00",
          "tree_id": "6e54e00e69dee0bcfceff63bb8fb412764a234bd",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/6caee149d4065da0cd5fcccdd84f4a8f0059a2d4"
        },
        "date": 1797093035889,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12922152,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10379128,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12922006,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2968008,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 924828,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117421,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 359073,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87026,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 36149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1158251,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 767841,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67340,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14481,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1322275,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2497624,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 831523,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 25290,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1437576,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 46151,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 676,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "581b5399323aaf1ad7b734f028531f032c8b4129",
          "message": "perf(receive): keep one lane pin per queued message (#2306)",
          "timestamp": "2026-12-12T08:44:37-03:00",
          "tree_id": "722baae9dc77abe10a1cc23dc9a0f297e9810a07",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/581b5399323aaf1ad7b734f028531f032c8b4129"
        },
        "date": 1797094013698,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12921896,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10378808,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12922014,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2967730,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 924828,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117421,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 359073,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 87026,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 36149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1158251,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 767841,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67340,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14481,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1322210,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2497633,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 831523,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 25290,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1437544,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 46150,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 676,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "8d8c6d369e38d51fccfe1ed45a2a542b92850d25",
          "message": "perf(sqlite): share AppState write inputs across retries (#2301)",
          "timestamp": "2026-12-12T08:45:03-03:00",
          "tree_id": "aaf09f7aa60807d6fa6d29af2238cc092946b353",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/8d8c6d369e38d51fccfe1ed45a2a542b92850d25"
        },
        "date": 1797096147790,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12919976,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10377144,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12917878,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2967730,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 924828,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117421,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 359073,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 86991,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 36149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1158251,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 766504,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67340,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14481,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1321856,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2497676,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 831523,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 25290,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1437538,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 46150,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 676,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "0d945f712f6adfcdd9d269bcd12e2f1608898681",
          "message": "perf(store): read AppState MAC batches under one in-memory lock (#2305)",
          "timestamp": "2026-12-12T08:45:31-03:00",
          "tree_id": "87bd39e4092de50a5e48acd990265088db63b27c",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/0d945f712f6adfcdd9d269bcd12e2f1608898681"
        },
        "date": 1797097035328,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12920360,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10377592,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12917862,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2967730,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 925854,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117421,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 359073,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 86991,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 36149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1158251,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 765909,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67340,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14481,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1321856,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2497706,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 832067,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 25313,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1437538,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 46150,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 676,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "fad52ac90a1fbbd939e4cd32629b0afc34107097",
          "message": "perf(cache): skip redundant PN and LID reads during local warm-up (#2308)",
          "timestamp": "2026-12-12T09:51:50-03:00",
          "tree_id": "47a63a53c6bc6c26be5c4292f5c433d0ee8ea0e3",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/fad52ac90a1fbbd939e4cd32629b0afc34107097"
        },
        "date": 1797098003782,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12920488,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10377656,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12917862,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2967762,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 925854,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117421,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 359073,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 86991,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 36149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1158251,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 765909,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67340,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14481,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1321856,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2497706,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 832067,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 25313,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1437553,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 46150,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 676,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "dd63942d7f793cfda943d0e95d67137f5472c1fd",
          "message": "test(sdk): check reexports in the consumer and keep wire fixtures in wacore (#2307)",
          "timestamp": "2026-12-12T09:52:12-03:00",
          "tree_id": "2588689fc121a008dc291a2d341538626d4edb5a",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/dd63942d7f793cfda943d0e95d67137f5472c1fd"
        },
        "date": 1797098407324,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12920488,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10377656,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12917862,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2967762,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 925854,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117421,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 359073,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 86991,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 36149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1158251,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 765909,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67340,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14481,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1321856,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2497706,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 832067,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 25313,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1437553,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 46150,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 676,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "615fd35a69764ebb849838a12ba925767797afeb",
          "message": "fix(retry): clamp oversized sender counts before requesting retransmission (#2315)",
          "timestamp": "2026-12-12T11:50:30-03:00",
          "tree_id": "6d5d82358c7c32de53362dcf2337db944affb291",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/615fd35a69764ebb849838a12ba925767797afeb"
        },
        "date": 1797098782778,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12920488,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10377720,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12917862,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2967857,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 925854,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117421,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 359073,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 86991,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 36149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1158251,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 765909,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67340,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14481,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1321856,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2497706,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 832114,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 25314,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1437492,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 46149,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 676,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "228758946+yanhenrique-dev@users.noreply.github.com",
            "name": "Yan Henridev",
            "username": "yanhenrique-dev"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "57fef18ba03840014b916da8dd57b40dfb5063d9",
          "message": "feat(app-state): add a setter for the keep archived chats setting (#2283)\n\nCo-authored-by: Yan Henrique <yanhenrique.dev@gmail.com>\nCo-authored-by: Yan Henrique <yanhenrique-dev@users.noreply.github.com>\nCo-authored-by: João Lucas <jlucaso@hotmail.com>",
          "timestamp": "2026-12-12T11:59:27-03:00",
          "tree_id": "44f9d23596a505fce36391f7e30a8f48efe0d11f",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/57fef18ba03840014b916da8dd57b40dfb5063d9"
        },
        "date": 1797100012690,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12920488,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10377720,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12917862,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2967857,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 925854,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117421,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 359073,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 86991,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 36149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1158251,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 765909,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67340,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14481,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1321856,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2497706,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 832114,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 25314,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1437492,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 46149,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 676,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "873ece3022983236b3a95078f58a97720887d860",
          "message": "fix(client): drain queued receipts before reader cleanup (#2309)",
          "timestamp": "2026-12-12T13:48:25-03:00",
          "tree_id": "e84c51ccab95b670bd4824bc12748ac753b590aa",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/873ece3022983236b3a95078f58a97720887d860"
        },
        "date": 1797100600662,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12921512,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10378616,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12921966,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2967847,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 925854,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117421,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 359073,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 86991,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 36149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1158251,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 765824,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67425,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14481,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1322638,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2497786,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 832114,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 25314,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1437738,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 46156,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 676,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "2cc8caa3d0ea5b18c45249015d2394af5626790f",
          "message": "test(client): account for target-specific mutex overhead in the layout budget (#2316)",
          "timestamp": "2026-12-12T13:48:43-03:00",
          "tree_id": "1396ccb73207163b8505a0dd9695cb1a3f937a03",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/2cc8caa3d0ea5b18c45249015d2394af5626790f"
        },
        "date": 1797102268024,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12921512,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10378616,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12921966,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2967847,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 925854,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117421,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 359073,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 86991,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 36149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1158251,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 765818,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67425,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14487,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1322638,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2497786,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 832114,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 25314,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1437738,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 46156,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 676,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "9eb7edaf2b79fc7709a892e01cd8940f35790408",
          "message": "fix(prekeys): reuse missing identity verdicts during cold group refreshes (#2314)",
          "timestamp": "2026-12-12T13:49:19-03:00",
          "tree_id": "9880fc5a724f042d0ac56e97e5c6e16e5142e6c9",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/9eb7edaf2b79fc7709a892e01cd8940f35790408"
        },
        "date": 1797106315736,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12935336,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10391480,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12934386,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2979053,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 926626,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117421,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 359073,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 86991,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 36149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1158251,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 765909,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67340,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14481,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1322659,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2498598,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 832114,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 25314,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1442444,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 46327,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 676,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "016e820c173a9a8aeeee6ac1cacf3a1d744ff787",
          "message": "test(send): keep polling scheduled sends until sender-key marking completes (#2317)",
          "timestamp": "2026-12-12T15:08:02-03:00",
          "tree_id": "75d84896c267b7e8d67b91e72093427cf4943d6e",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/016e820c173a9a8aeeee6ac1cacf3a1d744ff787"
        },
        "date": 1797106653776,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12935336,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10391480,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12934386,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2979053,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 926626,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117421,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 359073,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 86991,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 36149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1158251,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 765818,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67425,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14487,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1322659,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2498598,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 832114,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 25314,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1442444,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 46327,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 676,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "15d30b5166dbf6f34f87401f213297ef530ab8d3",
          "message": "fix(ci): measure the exact binary size base when its artifact is unavailable (#2318)",
          "timestamp": "2026-12-12T15:08:24-03:00",
          "tree_id": "aabfbf27a9f14b1c30897c709f4f878c8ea8f866",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/15d30b5166dbf6f34f87401f213297ef530ab8d3"
        },
        "date": 1797107595275,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12935336,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10391480,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12934386,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2979053,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 926626,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117421,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 359073,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 86991,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 36149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1158251,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 765818,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67425,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14487,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1322659,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2498598,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 832114,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 25314,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1442444,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 46327,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 676,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "8933b0484641d366bb514582e064c1a87c1dca30",
          "message": "test(sqlite): cover restart during upgrades from the v0.8.0 schema (#2319)",
          "timestamp": "2026-12-12T16:52:36-03:00",
          "tree_id": "ddbb0e7779eafd73bd36910162b1a31d2cc627cf",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/8933b0484641d366bb514582e064c1a87c1dca30"
        },
        "date": 1797109253378,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12935336,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10391480,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12934386,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2979053,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 926626,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117421,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 359073,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 86991,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 36149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1158251,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 765818,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67340,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14572,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1322659,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2498598,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 832114,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 25314,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1442444,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 46327,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 676,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "cf8a1260b8ff3e89626939fb44670485a2be09de",
          "message": "test(message): share SQLite client setup across receive tests (#2320)",
          "timestamp": "2026-12-12T16:52:53-03:00",
          "tree_id": "16ea17d6550191b879484b185559116d556303bc",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/cf8a1260b8ff3e89626939fb44670485a2be09de"
        },
        "date": 1797112788911,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12935336,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10391480,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12934386,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2979053,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 926626,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117421,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 359073,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 86991,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 36149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1158251,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 765824,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67425,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14481,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1322659,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2498598,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 832114,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 25314,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1442444,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 46327,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 676,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "af1dd48916a9b2598d85519c9e9479e47b7decda",
          "message": "fix(message): authorize legacy edit/revoke before dispatch (#2272)",
          "timestamp": "2026-12-12T19:07:44-03:00",
          "tree_id": "9a07fcc8946a98f600a38c941df0387fa958feee",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/af1dd48916a9b2598d85519c9e9479e47b7decda"
        },
        "date": 1797116752581,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12928296,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10383160,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12926382,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2970698,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 926669,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117421,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 359073,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 86991,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 36149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1158251,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 765824,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67425,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14481,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1322785,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2498317,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 832114,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 25314,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1448783,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 46479,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 676,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "86e9496db20bf9f750346106498f33a052e177f1",
          "message": "test(send): cover LID group sends after recreating a SQLite client (#2321)",
          "timestamp": "2026-12-12T19:07:59-03:00",
          "tree_id": "589aa9cc199fafa1a3b1c1d16829699ecdbaa362",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/86e9496db20bf9f750346106498f33a052e177f1"
        },
        "date": 1797116899377,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12928296,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10383160,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12926382,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2970698,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 926669,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117421,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 359073,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 86991,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 36149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1158251,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 765818,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67425,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14487,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1322785,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2498317,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 832114,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 25314,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1448783,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 46479,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 676,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "55464917+jlucaso1@users.noreply.github.com",
            "name": "João Lucas",
            "username": "jlucaso1"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "c8259fad0a9d8332a82079a3a6308f11f07a2c8e",
          "message": "fix(transport): release mutexes before WebSocket close and resource reporting (#2322)",
          "timestamp": "2026-12-12T19:08:46-03:00",
          "tree_id": "2941b5875648468114d02c032a845a256f2e8eef",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/c8259fad0a9d8332a82079a3a6308f11f07a2c8e"
        },
        "date": 1797118513377,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12928296,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10383224,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12926398,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2970698,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 926669,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117421,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 359073,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 86991,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 36149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1158251,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 765824,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67527,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14481,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1322767,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2498317,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 832114,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 25314,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1448783,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 46479,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 676,
            "unit": "crates"
          }
        ]
      },
      {
        "commit": {
          "author": {
            "email": "228758946+yanhenrique-dev@users.noreply.github.com",
            "name": "Yan Henridev",
            "username": "yanhenrique-dev"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "c6d03a7089041761591ae1157367a93274f106d9",
          "message": "fix(contacts): expose the verified level on VerifiedName (#2323)\n\nCo-authored-by: Yan Henrique <yanhenrique-dev@users.noreply.github.com>",
          "timestamp": "2026-12-12T19:09:18-03:00",
          "tree_id": "c17376a532f0ab02abf85c6d227b7a57d8f4080f",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/c6d03a7089041761591ae1157367a93274f106d9"
        },
        "date": 1797119562316,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12929576,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10384440,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12930470,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2970714,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 927742,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 117421,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 359073,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 86991,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 36149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1158251,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 765818,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 67442,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 14572,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1322944,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2498317,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 832417,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 25320,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1448840,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 46481,
            "unit": "copies"
          },
          {
            "name": "deps crates (Cargo.lock)",
            "value": 676,
            "unit": "crates"
          }
        ]
      }
    ]
  }
}