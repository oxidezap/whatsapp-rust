window.BENCHMARK_DATA = {
  "lastUpdate": 1796142181599,
  "repoUrl": "https://github.com/oxidezap/whatsapp-rust",
  "entries": {
    "whatsapp-rust binary size": [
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
          "id": "bd8de8d7470d3099e5b0a772da40dff524c61cc4",
          "message": "perf(sqlite): prepare singleton sender-key status writes (#1948)\n\nCo-authored-by: codspeed[bot] <117304815+codspeed[bot]@users.noreply.github.com>",
          "timestamp": "2026-11-18T14:08:19-03:00",
          "tree_id": "c7f176a8864e4310fb1b52a13386c230034cd254",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/bd8de8d7470d3099e5b0a772da40dff524c61cc4"
        },
        "date": 1795036485837,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 13077160,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10664312,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 13076215,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2983861,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 970958,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 115587,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 240705,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 80354,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1919257,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 629579,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 70249,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12706,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1235431,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2323882,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 753216,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24468,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1255758,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 40948,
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
          "id": "a99b3c394f882b5703ad7ed3d5a747986cc928bb",
          "message": "bench(client_receive): settle the signal flush worker before each measured receive (#1954)\n\nCo-authored-by: codspeed[bot] <117304815+codspeed[bot]@users.noreply.github.com>",
          "timestamp": "2026-11-18T14:08:02-03:00",
          "tree_id": "db1e22fe2af5d2cfa0d87d52e6663ddc2f5286af",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/a99b3c394f882b5703ad7ed3d5a747986cc928bb"
        },
        "date": 1795036514910,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 13074088,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10661944,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 13071759,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2983861,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 970958,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 115587,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 240705,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 80354,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1919257,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 627260,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 70249,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12706,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1235431,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2323882,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 753216,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24468,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1255758,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 40948,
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
          "id": "a7ffc0b563fb0aaec03baa58841a51cadb44a442",
          "message": "perf(signal): reuse the oldest receiver chain slot (#1955)",
          "timestamp": "2026-11-18T14:08:34-03:00",
          "tree_id": "214dd43e6cbae94c1d4f568c1f322ec25e62b3e6",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/a7ffc0b563fb0aaec03baa58841a51cadb44a442"
        },
        "date": 1795036974999,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 13077416,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10664504,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 13076207,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2983861,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 970958,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 115587,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 240793,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 80454,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1919257,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 629579,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 70249,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12706,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1235431,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2323882,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 753216,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24468,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1255780,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 40948,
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
          "id": "4c741ba49ca28548a7bb60e7affe44467fdd1f9b",
          "message": "bench(receive): add server-paced offline replay (#1956)",
          "timestamp": "2026-11-18T14:09:07-03:00",
          "tree_id": "9e3a9c61a896d03194219aa81c7df6f202a60974",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/4c741ba49ca28548a7bb60e7affe44467fdd1f9b"
        },
        "date": 1795038032503,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 13077416,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10664504,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 13076207,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2983861,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 970958,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 115587,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 240793,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 80454,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1919257,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 629579,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 70249,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12706,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1235431,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2323882,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 753216,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24468,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1255780,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 40948,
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
          "id": "e3a0cdf6388e81fce06b35ef64bb5ce3556feba4",
          "message": "perf(signal): reuse the oldest archived session slot (#1957)",
          "timestamp": "2026-11-18T14:09:20-03:00",
          "tree_id": "a8cf18c136235b27d319a57b4a040902bd576717",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/e3a0cdf6388e81fce06b35ef64bb5ce3556feba4"
        },
        "date": 1795038389795,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 13077160,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10664184,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 13076223,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2983861,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 970958,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 115587,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 240523,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 80454,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1919257,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 629579,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 70249,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12706,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1235431,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2323882,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 753216,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24468,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1255780,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 40948,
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
          "id": "81d4b522d4c391e3e03f7033c7e16d2f95a725db",
          "message": "perf(signal): decode stored chain keys without a field vector (#1959)",
          "timestamp": "2026-11-18T14:21:23-03:00",
          "tree_id": "2963f3f4cf56a21d7c367fa1b59067671287fb69",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/81d4b522d4c391e3e03f7033c7e16d2f95a725db"
        },
        "date": 1795039933051,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 13077288,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10664248,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 13076223,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2983861,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 970958,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 115587,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 240555,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 80454,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1919257,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 629579,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 70249,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12706,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1235431,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2323882,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 753216,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24468,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1255780,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 40948,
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
          "id": "8f554e4bec919e23baa5c24e89ed13bd700342bc",
          "message": "perf(appstate): fold snapshot MACs without an intermediate vector (#1958)",
          "timestamp": "2026-11-18T14:21:50-03:00",
          "tree_id": "9b05aa7ab084c740ece16808a6133da5de648269",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/8f554e4bec919e23baa5c24e89ed13bd700342bc"
        },
        "date": 1795042243808,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 13077672,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10664632,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 13076223,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2983861,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 971356,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 115587,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 240555,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 80454,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1919257,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 629579,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 70249,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12706,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1235431,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2323882,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 753243,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24469,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1255780,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 40948,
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
          "id": "37c6cd601ad53449688d72d99eaadbbdf4737f1f",
          "message": "perf(cache): reclaim orphaned group device memos (#1961)",
          "timestamp": "2026-11-18T15:47:42-03:00",
          "tree_id": "9a47e7a718afa28d8e38e9618795b3c0b1f717b0",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/37c6cd601ad53449688d72d99eaadbbdf4737f1f"
        },
        "date": 1795047045247,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 13082152,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10668920,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 13080347,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2987516,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 971356,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 115587,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 240555,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 80454,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1919257,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 629579,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 70249,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12706,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1236021,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2323882,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 753243,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24469,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1257382,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41004,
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
          "id": "a6a59127953718fbb862945b4a9bf84629c91021",
          "message": "perf(signal): encode two-byte storage varints directly (#1960)",
          "timestamp": "2026-11-18T15:47:53-03:00",
          "tree_id": "56b3e3a0970a4bee4eaba767fb16873d3f86a5a8",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/a6a59127953718fbb862945b4a9bf84629c91021"
        },
        "date": 1795047130604,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 13082408,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10669112,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 13080355,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2987516,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 971356,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 115587,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 240771,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 80454,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1919257,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 629579,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 70249,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12706,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1236021,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2323882,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 753243,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24469,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1257382,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41004,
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
          "id": "190b20a831c2d95aab6942fa3f7420a96b427890",
          "message": "perf(appstate): avoid quadratic snapshot winner scans (#1962)",
          "timestamp": "2026-11-18T15:48:03-03:00",
          "tree_id": "79ca2765f38506844af7266b9a3fb27ce370cae1",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/190b20a831c2d95aab6942fa3f7420a96b427890"
        },
        "date": 1795049823076,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 13095208,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10680824,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 13092771,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2987516,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 972781,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 115587,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 240771,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 90160,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1919257,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 629579,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 70249,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12706,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1236620,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2323897,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 753243,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24469,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1257382,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41004,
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
          "id": "167592af9be98239d813cdecd4f2e1d95f4808cc",
          "message": "perf(receive): avoid singleton pending journal allocations (#1963)",
          "timestamp": "2026-11-18T16:46:18-03:00",
          "tree_id": "4f7d0fcb275b57cd9abcf319a9dfa61f1b0cfde5",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/167592af9be98239d813cdecd4f2e1d95f4808cc"
        },
        "date": 1795051298735,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 13096360,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10681848,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 13092779,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2988081,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 972781,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 115587,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 240771,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 90160,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1919257,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 629579,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 70249,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12706,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1236598,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2324384,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 753243,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24469,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1258357,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41013,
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
          "id": "95ef969e8c42dafaadb8930582d0382b6987830d",
          "message": "perf(appstate): reuse snapshot winners for validation and decode (#1964)",
          "timestamp": "2026-11-18T17:22:39-03:00",
          "tree_id": "ca9f8c92fdef5efe8c081452eab001548e0ef431",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/95ef969e8c42dafaadb8930582d0382b6987830d"
        },
        "date": 1795054490296,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 13089192,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10675256,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 13088667,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2988081,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 971110,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 115587,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 240771,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 85211,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1919257,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 629579,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 70249,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12706,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1236598,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2324384,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 753269,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24472,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1258357,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41013,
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
          "id": "7e7e65f0a3e83aead8336971d1c1a2fc9ae3b15e",
          "message": "perf(history): skip redundant message field lookups (#1965)",
          "timestamp": "2026-11-18T18:18:17-03:00",
          "tree_id": "66b1a13bc7744ea50df8ce34786ea3ee582dcb7b",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/7e7e65f0a3e83aead8336971d1c1a2fc9ae3b15e"
        },
        "date": 1795059479548,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 13089960,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10676024,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 13088667,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2988081,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 971852,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 115587,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 240771,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 85211,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1919257,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 629579,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 70249,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12706,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1236598,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2324384,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 753272,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24472,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1258357,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41013,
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
          "id": "278723615d3ab7481df320a8ea268da2aede5be7",
          "message": "perf(usync): append registry devices directly to batch results (#1966)",
          "timestamp": "2026-11-18T18:18:47-03:00",
          "tree_id": "2a03bb3d5fb28d0ad9f15526fe508839f1eba263",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/278723615d3ab7481df320a8ea268da2aede5be7"
        },
        "date": 1795061384882,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 13091624,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10677496,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 13088635,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2988714,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 971852,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 115587,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 240771,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 85211,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1919257,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 629579,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 70249,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12706,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1237446,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2324384,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 753272,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24472,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1258435,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41020,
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
          "id": "82bfbea06a4f65f3fd0420f7152b1d873e83cbf0",
          "message": "perf(sqlite): stream app-state MAC rows into batch results (#1967)",
          "timestamp": "2026-11-18T18:19:10-03:00",
          "tree_id": "5754d501c75d4fdfa9c1c07de683035ebcd67032",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/82bfbea06a4f65f3fd0420f7152b1d873e83cbf0"
        },
        "date": 1795061863417,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 13091880,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10677752,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 13088675,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2988714,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 971852,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 115587,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 240771,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 85211,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1919257,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 629880,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 70249,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12706,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1237439,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2324384,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 753272,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24472,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1258435,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41020,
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
          "id": "5d53fe2a2a719cb18ea28faaa59d68a1a5586e5a",
          "message": "perf(sqlite): hash pending inbound revisions without copying blobs (#1968)",
          "timestamp": "2026-11-18T18:36:23-03:00",
          "tree_id": "92cfc1c218af131ca13a31b14d07b6944d28d8e8",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/5d53fe2a2a719cb18ea28faaa59d68a1a5586e5a"
        },
        "date": 1795061905161,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 13094312,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10679992,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 13092755,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2988714,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 971852,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 115587,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 240771,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 85211,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1919257,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 632061,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 70249,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12706,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1237454,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2324402,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 753272,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24472,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1258435,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41020,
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
          "id": "fd97c91eccc89fc51733ed15ad93de55f6442b7d",
          "message": "perf(receive): inline dedup state for the first delivery per key (#1969)",
          "timestamp": "2026-11-18T19:12:35-03:00",
          "tree_id": "0bd9a9ab1fcaae023c420723a65bf136b6169b1d",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/fd97c91eccc89fc51733ed15ad93de55f6442b7d"
        },
        "date": 1795066758978,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 13094440,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10679992,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 13092763,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2987957,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 971852,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 115587,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 240771,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 85211,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1919257,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 632061,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 70249,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12706,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1237454,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2325140,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 753272,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24472,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1259389,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41031,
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
          "id": "66c1ec5b488988076925698e83c3e1752581131c",
          "message": "perf(receive): borrow live pending deliveries without durability hooks (#1970)",
          "timestamp": "2026-11-18T19:12:48-03:00",
          "tree_id": "216ccc70bf20c242b3dabbe97719711f82509be5",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/66c1ec5b488988076925698e83c3e1752581131c"
        },
        "date": 1795070881263,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 13095720,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10681144,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 13092763,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2988965,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 971852,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 115587,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 240771,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 85211,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1919257,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 632061,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 70249,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12706,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1237618,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2325156,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 753272,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24472,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1259880,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41047,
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
          "id": "535ef9f1365ab53069ad3512d3954736b00e4081",
          "message": "perf(cache): compact retained dispatch claims (#1971)",
          "timestamp": "2026-11-18T19:37:40-03:00",
          "tree_id": "1ded70c1fd9287ea84634551c643ccdc9f3d23fa",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/535ef9f1365ab53069ad3512d3954736b00e4081"
        },
        "date": 1795070904780,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 13095208,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10680824,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 13092795,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2989144,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 971852,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 115587,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 240771,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 85211,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1919257,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 632061,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 70249,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12706,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1237628,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2324722,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 753272,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24472,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1259480,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41047,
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
          "id": "a8346d47210a2bacb57cb21379e65dfa11a502ba",
          "message": "perf(cache): expire dispatch claims without collecting keys (#1972)",
          "timestamp": "2026-11-18T19:46:26-03:00",
          "tree_id": "f7738fcc900c791221b0675cf2d4395bae108539",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/a8346d47210a2bacb57cb21379e65dfa11a502ba"
        },
        "date": 1795071975582,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 13095080,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10680632,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 13092795,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2988952,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 971852,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 115587,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 240771,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 85211,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1919257,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 632061,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 70249,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12706,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1237628,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2324722,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 753272,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24472,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1258900,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41021,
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
          "id": "e73543a8953e18da34f435737ada3b0eff87a781",
          "message": "perf(receive): reserve one deferred plaintext at the end of a stanza (#1973)",
          "timestamp": "2026-11-18T20:24:02-03:00",
          "tree_id": "80a0a6221bbd965af2b775e1586c6f21dda4add5",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/e73543a8953e18da34f435737ada3b0eff87a781"
        },
        "date": 1795074365794,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 13095208,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10680760,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 13092795,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2989047,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 971852,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 115587,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 240771,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 85211,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1919257,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 632061,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 70249,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12706,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1237628,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2324722,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 753272,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24472,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1258966,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41023,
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
          "id": "689107ffc085d38edcc8ae3e748baf0e691764b3",
          "message": "perf(receive): reuse the chat lane processing future while draining (#1974)",
          "timestamp": "2026-11-18T20:25:22-03:00",
          "tree_id": "f6b170b0875cb4cf08b3f88d091c009dd4c11e8b",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/689107ffc085d38edcc8ae3e748baf0e691764b3"
        },
        "date": 1795075063787,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 13094824,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10680504,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 13092771,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2988880,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 971852,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 115587,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 240771,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 85211,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1919257,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 632061,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 70249,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12706,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1237600,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2324722,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 753272,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24472,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1258858,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41023,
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
          "id": "a80c1e935924fab7e34dc3aa9758b6a9918a9481",
          "message": "perf(receive): allocate chat queue slots on demand (#1975)",
          "timestamp": "2026-11-18T21:23:00-03:00",
          "tree_id": "7ae821b976047619710420aa2770faa2b5a80a40",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/a80c1e935924fab7e34dc3aa9758b6a9918a9481"
        },
        "date": 1795077542546,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 13100456,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10685880,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 13096907,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2991580,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 971852,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 115587,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 240771,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 85211,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1919257,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 632061,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 70249,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12706,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1238681,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2326247,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 753272,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24472,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1258622,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41014,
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
          "id": "a3f1c2b1927e76ad54336fe53f71f7f67f3e4a8e",
          "message": "perf(receive): store chat budget keys once (#1976)",
          "timestamp": "2026-11-18T21:29:10-03:00",
          "tree_id": "bf5106c19f0d7d82f7f56d6a77b3691175eb8140",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/a3f1c2b1927e76ad54336fe53f71f7f67f3e4a8e"
        },
        "date": 1795078483332,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 13101864,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10687160,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 13100971,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2992811,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 971852,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 115587,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 240771,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 85211,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1919257,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 632061,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 70249,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12706,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1238681,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2326247,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 753272,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24472,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1258328,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41004,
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
          "id": "84da8d71e5bfb8aa40d0bfcfa0ad1091af81dc16",
          "message": "perf(prekeys): reuse upload buffers during startup (#1977)",
          "timestamp": "2026-11-18T21:45:12-03:00",
          "tree_id": "f5dc1ebb9cd84e3b229efb7223634378680064a9",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/84da8d71e5bfb8aa40d0bfcfa0ad1091af81dc16"
        },
        "date": 1795080665021,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 13101736,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10686968,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 13100971,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2992828,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 971688,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 115587,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 240771,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 85211,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1919257,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 632061,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 70249,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12706,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1238665,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2326247,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 753272,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24472,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1258330,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41005,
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
          "id": "527526e543ca05213cc155cd6dc77e936fb49f22",
          "message": "perf(prekeys): reuse record scratch during generation (#1978)",
          "timestamp": "2026-11-18T22:05:31-03:00",
          "tree_id": "c7ab0d4dbd302b42e86b8f26c1f9ffa1dc769caa",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/527526e543ca05213cc155cd6dc77e936fb49f22"
        },
        "date": 1795084607705,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 13104680,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10689848,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 13101003,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2993600,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 973954,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 115587,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 240656,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 85211,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1919214,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 632061,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 70249,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12706,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1238665,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2326247,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 753272,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24472,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1258497,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41008,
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
          "id": "87040bc2e9588573c7ff1a9ef6b852c3ad489869",
          "message": "bench: avoid materializing uncaptured wire nodes (#1979)",
          "timestamp": "2026-11-18T22:05:42-03:00",
          "tree_id": "8ed1ed46f9d47818c29720624af108bf2b4587be",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/87040bc2e9588573c7ff1a9ef6b852c3ad489869"
        },
        "date": 1795085462092,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 13104680,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10689848,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 13101003,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2993600,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 973954,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 115587,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 240656,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 85211,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1919214,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 632061,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 70249,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12706,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1238665,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2326247,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 753272,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24472,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1258497,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41008,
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
          "id": "7bef7ce4f1bdd4b2275294fdc67793f7dba9f05a",
          "message": "perf(prekeys): reserve the encoded upload size (#1980)",
          "timestamp": "2026-11-18T22:37:12-03:00",
          "tree_id": "29b7d11588aa0010ee3e0703fbc7274c775c0425",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/7bef7ce4f1bdd4b2275294fdc67793f7dba9f05a"
        },
        "date": 1795089106950,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 13104680,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10689848,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 13101003,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2993600,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 973954,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 115587,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 240656,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 85211,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1919214,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 632061,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 70249,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12706,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1238665,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2326247,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 753272,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24472,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1258497,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41008,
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
          "id": "eba0037d4898f019dbe0281ef7297300003f2d06",
          "message": "perf(receive): size single-payload retention buffers on first use (#1981)",
          "timestamp": "2026-11-18T22:38:21-03:00",
          "tree_id": "25632202b7a661a1d4d583ac52a957badd3527b8",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/eba0037d4898f019dbe0281ef7297300003f2d06"
        },
        "date": 1795089453960,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 13104936,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10690104,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 13101003,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2993811,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 973954,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 115587,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 240656,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 85211,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1919214,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 632061,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 70249,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12706,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1238665,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2326247,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 753272,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24472,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1258534,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41008,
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
          "id": "a22d673dc7961139b9edeaadf3660c8b6818a192",
          "message": "bench(client_receive): settle the flush worker and glibc's fastbins before each measured receive (#1982)\n\nCo-authored-by: codspeed[bot] <117304815+codspeed[bot]@users.noreply.github.com>\nCo-authored-by: João Lucas <jlucaso@hotmail.com>",
          "timestamp": "2026-11-18T22:43:27-03:00",
          "tree_id": "08f577c7bd114eb2ab7f7f3ef737cad7707c749d",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/a22d673dc7961139b9edeaadf3660c8b6818a192"
        },
        "date": 1795094375427,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 13104936,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10690104,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 13101003,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2993811,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 973954,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 115587,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 240656,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 85211,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1919214,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 632061,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 70249,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12706,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1238665,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2326247,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 753272,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24472,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1258534,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41008,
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
          "id": "a5676ff0f976247eecccb32aed475847ff62414a",
          "message": "bench: use virtual time for offline replay (#1984)",
          "timestamp": "2026-11-18T23:03:05-03:00",
          "tree_id": "15122fd9e43200b91d4edef28721789509bb7afd",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/a5676ff0f976247eecccb32aed475847ff62414a"
        },
        "date": 1795095132697,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 13105192,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10690296,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 13101003,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2993811,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 973954,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 115587,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 240656,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 85211,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1919214,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 632268,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 70249,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12706,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1238643,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2326247,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 753272,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24472,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1258534,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41008,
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
          "id": "bd04db86e16667b57046790a777f49223ab1c9b2",
          "message": "perf(sqlite): share pending inbound keys across retries (#1983)",
          "timestamp": "2026-11-18T22:46:46-03:00",
          "tree_id": "5a1a0afe01b4369f6bdbe4977f3147b5689d8ad3",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/bd04db86e16667b57046790a777f49223ab1c9b2"
        },
        "date": 1795095165811,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 13105192,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10690296,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 13101003,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2993811,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 973954,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 115587,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 240656,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 85211,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1919214,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 632268,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 70249,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12706,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1238643,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2326247,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 753272,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24472,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1258534,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41008,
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
          "id": "81151e1b8dd9425def17fe4485a2684b65f519a2",
          "message": "perf(groups): probe one word in topology filters (#1985)",
          "timestamp": "2026-11-18T23:16:41-03:00",
          "tree_id": "fe3beb58211bc971d166de761fb47c49f9bfde65",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/81151e1b8dd9425def17fe4485a2684b65f519a2"
        },
        "date": 1795096654287,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 13105064,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10690296,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 13100955,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2993787,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 973954,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 115587,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 240656,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 85211,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1919214,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 632268,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 70249,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12706,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1238709,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2326247,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 753272,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24472,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1258467,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41008,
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
          "id": "08f07dd9ec0cb5a7350746ecb1a747ad50c2c4d1",
          "message": "perf(keepalive): await reconnect after leaving the probe loop (#1986)",
          "timestamp": "2026-11-18T23:29:50-03:00",
          "tree_id": "c1c6f12ba0f28a39affea78b1cad8f27733a0a07",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/08f07dd9ec0cb5a7350746ecb1a747ad50c2c4d1"
        },
        "date": 1795099334770,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 13104552,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10689848,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 13100931,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2993378,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 973954,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 115587,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 240656,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 85211,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1919214,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 632268,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 70249,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12706,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1238655,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2326247,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 753272,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24472,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1258389,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41008,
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
          "id": "46e32ded6a54d73022f2a91dc2fde9cc79180ca5",
          "message": "perf(send): share the send pipeline poll body (#1987)",
          "timestamp": "2026-11-19T00:43:46-03:00",
          "tree_id": "7c428e7fb53729107fca62b5bf326e3a2eec98f4",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/46e32ded6a54d73022f2a91dc2fde9cc79180ca5"
        },
        "date": 1795105262861,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12589352,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10218808,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12591475,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2694221,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 854928,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112532,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 226586,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 84036,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1919313,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 632268,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 69444,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12706,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1224250,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2308653,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 753272,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24472,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1258397,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41012,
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
          "id": "33bce9c279686d696a8f4f4990a8cd40ec262cab",
          "message": "perf(edit): reuse drop glue when rebuilding legacy edits (#1988)",
          "timestamp": "2026-11-19T00:43:57-03:00",
          "tree_id": "600ee4a07953522ed84894d42da64740a5c6e97d",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/33bce9c279686d696a8f4f4990a8cd40ec262cab"
        },
        "date": 1795105300041,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12574504,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10206520,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12575075,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2682781,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 854928,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112532,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 226586,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 84036,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1919313,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 632268,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 69444,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12706,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1223705,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2308653,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 753272,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24472,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1257807,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41012,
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
          "id": "a88f2b5f574572a18b11cb746822a59a623304a6",
          "message": "perf(proto): share the ContextInfo clone body (#1989)",
          "timestamp": "2026-11-19T00:58:57-03:00",
          "tree_id": "7d695d6436ab54c5330481eb3d0c9cc144bdb7b4",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/a88f2b5f574572a18b11cb746822a59a623304a6"
        },
        "date": 1795107019394,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12553512,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10185528,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12554571,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2682781,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 854928,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112532,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 226586,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 84036,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1897671,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 632268,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 69444,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12706,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1224379,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2308653,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 743679,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24207,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1257807,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41012,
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
          "id": "14661bb400be0b1d68a1b92064f847894ecf6c41",
          "message": "perf(cache): share custom cache JSON decoding (#1990)",
          "timestamp": "2026-11-19T01:07:09-03:00",
          "tree_id": "0eac3138b733137aaa66bcd05e792ee443d713c2",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/14661bb400be0b1d68a1b92064f847894ecf6c41"
        },
        "date": 1795108173552,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12529704,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10163000,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12529655,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2673067,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 854928,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112532,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 226586,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 84036,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1897671,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 632268,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 69444,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12706,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1224600,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2295659,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 743679,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24207,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1257869,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41008,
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
          "id": "3f6982dc025ccc3e6e64843f85976d5e89b467ee",
          "message": "bench(signal): consolidate the heap after building stored backlogs (#1991)\n\nCo-authored-by: codspeed[bot] <117304815+codspeed[bot]@users.noreply.github.com>",
          "timestamp": "2026-11-19T09:20:42-03:00",
          "tree_id": "31cecbd45e1872683f40145b385073bd6c0141c1",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/3f6982dc025ccc3e6e64843f85976d5e89b467ee"
        },
        "date": 1795115902491,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12529704,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10163000,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12529655,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2673067,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 854928,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112532,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 226586,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 84036,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1897671,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 632268,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 69444,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12706,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1224600,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2295659,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 743679,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24207,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1257869,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41008,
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
          "id": "42ed6b0679aec1be4c1e5b08966e3f20894665af",
          "message": "fix(business): route visitor and owner catalog reads over HTTP (#1993)",
          "timestamp": "2026-11-19T11:44:29-03:00",
          "tree_id": "41913b48cbba6c4a149ff0c995596c06051ec2b3",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/42ed6b0679aec1be4c1e5b08966e3f20894665af"
        },
        "date": 1795120923340,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12531880,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10165112,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12529663,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2674859,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 854928,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 226586,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 84036,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1897671,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 632268,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 69444,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12706,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1224744,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2295659,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 744491,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24222,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1260076,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41079,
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
          "id": "bc3515eb53da6e19a62f78a9b169127257b1c87f",
          "message": "perf(demo): default to two Tokio workers (#1994)",
          "timestamp": "2026-11-19T12:36:59-03:00",
          "tree_id": "6afe341ea5e145c61a5cd99dd48a36994911b3d8",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/bc3515eb53da6e19a62f78a9b169127257b1c87f"
        },
        "date": 1795123042619,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12534440,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10167672,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12533807,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2674859,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 854928,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 226586,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 84036,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1897671,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 632268,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 69444,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12706,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1224744,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2298220,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 744491,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24222,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1260076,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41079,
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
          "id": "3d0a2613cefc805e7e1009313212154c49300792",
          "message": "fix(proto): scope clone-on-copy lint to generated clones (#1995)",
          "timestamp": "2026-11-19T12:37:41-03:00",
          "tree_id": "95914b1e544a11b832532a5501906030e818db81",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/3d0a2613cefc805e7e1009313212154c49300792"
        },
        "date": 1795123219434,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12534440,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10167672,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12533807,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2674859,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 854928,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 226586,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 84036,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1897671,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 632268,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 69444,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12706,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1224744,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2298220,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 744491,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24222,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1260076,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41079,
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
          "id": "1e9c13d8fb6c3f886340ec9c90a74d6e03cbbbb3",
          "message": "perf(replay): keep offline pacing guards inline (#1996)",
          "timestamp": "2026-11-19T12:50:06-03:00",
          "tree_id": "88f0554143fc7be43da5e80eca5a0f68d794b2de",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/1e9c13d8fb6c3f886340ec9c90a74d6e03cbbbb3"
        },
        "date": 1795126117547,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12534056,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10167352,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12533807,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2674649,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 854928,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 226586,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 84036,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1897671,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 632268,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 69444,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12706,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1224629,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2298220,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 744491,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24222,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1260034,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41076,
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
          "id": "96134955d67d678330cd3f40470acb6483b43de6",
          "message": "perf(prekeys): skip max query for valid watermarks (#1997)",
          "timestamp": "2026-11-19T12:56:14-03:00",
          "tree_id": "9773c53b8a3255774b25ebe1e4efa763e254ad8f",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/96134955d67d678330cd3f40470acb6483b43de6"
        },
        "date": 1795126575384,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12534056,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10167352,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12533791,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2674897,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 854928,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 226369,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 84036,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1897671,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 632268,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 69444,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12706,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1224629,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2298220,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 744491,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24222,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1260081,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41077,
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
          "id": "a7f23985bda8bc38f46707a0b4c2136650426c14",
          "message": "perf(cache): inline durable LID-PN markers (#1998)",
          "timestamp": "2026-11-19T13:07:22-03:00",
          "tree_id": "730b45b71d068682dea8899afb96a253d31fbd0e",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/a7f23985bda8bc38f46707a0b4c2136650426c14"
        },
        "date": 1795130234839,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12539176,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10172408,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12537887,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2678139,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 854928,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 226369,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 84036,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1897671,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 632268,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 69444,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12706,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1226439,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2298220,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 744491,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24222,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1260900,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41097,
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
          "id": "528557cee542a93044d61bdfcd059880e7bc3643",
          "message": "perf(prekeys): stream bundle digest validation (#1999)",
          "timestamp": "2026-11-19T13:10:49-03:00",
          "tree_id": "b06275f5aae3189443cdfffc02352f6e0ad6efc6",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/528557cee542a93044d61bdfcd059880e7bc3643"
        },
        "date": 1795130583356,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12537640,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10171256,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12537911,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2678223,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 854029,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 226369,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 84036,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1897671,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 632268,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 69444,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12706,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1225842,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2298499,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 744622,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24228,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1261380,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41092,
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
          "id": "89ff4aafe98adfb4162e8fbeea283e40f0b5910a",
          "message": "perf(sqlite): stream prekey batch rows (#2000)",
          "timestamp": "2026-11-19T13:34:43-03:00",
          "tree_id": "3de95824af153fb159d9987ffb0043ca15d97c4e",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/89ff4aafe98adfb4162e8fbeea283e40f0b5910a"
        },
        "date": 1795135065561,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12537128,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10170744,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12537911,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2678223,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 854029,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 226369,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 84036,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1897671,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 631779,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 69444,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12706,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1225842,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2298499,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 744622,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24228,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1261380,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41092,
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
          "id": "9be915e01d7150ce221342b8977495216dbd5761",
          "message": "perf(sqlite): stream batched Signal session reads (#2001)",
          "timestamp": "2026-11-19T13:35:10-03:00",
          "tree_id": "456170bb88f6a79931ba7f989d91af6f43534e97",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/9be915e01d7150ce221342b8977495216dbd5761"
        },
        "date": 1795135762873,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12536872,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10170488,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12537895,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2678223,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 854029,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 226369,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 84036,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1897671,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 631453,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 69444,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12706,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1225919,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2298499,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 744622,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24228,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1261380,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41092,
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
          "id": "36d2cd35af650066be21ea497ecca197add23698",
          "message": "perf(signal): streamline cold session prefetch (#2002)",
          "timestamp": "2026-11-19T13:36:21-03:00",
          "tree_id": "9e0e943b02f61fab4fb9f1bca6d7c3664fd223e6",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/36d2cd35af650066be21ea497ecca197add23698"
        },
        "date": 1795136079233,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12537000,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10170680,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12537919,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2678369,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 854029,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 226369,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 84036,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1897671,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 631453,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 69444,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12706,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1225967,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2298499,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 744622,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24228,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1262217,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41127,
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
          "id": "76bb5f4354747e5c9b6f195790cb597c42eed3cc",
          "message": "perf(signal): prefetch SQLite identities for send fanout (#2003)",
          "timestamp": "2026-11-19T14:03:08-03:00",
          "tree_id": "8835e925bf0b6a85e2de986ae1dc8dca4cefdc5b",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/76bb5f4354747e5c9b6f195790cb597c42eed3cc"
        },
        "date": 1795140789468,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12564392,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10190008,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12559255,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2684328,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 854158,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 226369,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 84036,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1897770,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 642407,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 69444,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12706,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1228044,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2298521,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 744622,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24228,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1264623,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41216,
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
          "id": "e96a59698d1227f24abbffbcb797a0b53a10034b",
          "message": "perf(sqlite): reuse sender-key status batch binds (#2004)",
          "timestamp": "2026-11-19T14:03:58-03:00",
          "tree_id": "65a9e3c6aed124d51116294e37fc15aa65607d72",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/e96a59698d1227f24abbffbcb797a0b53a10034b"
        },
        "date": 1795140860238,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12560552,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10186808,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12555175,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2684328,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 854158,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 226369,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 84036,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1897770,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 639226,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 69444,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12706,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1228044,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2298521,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 744622,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24228,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1264623,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41216,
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
          "id": "306f69b26ae852eeb3e94981896a6686bbdbae90",
          "message": "perf(replay): skip journal alias scans for unique IDs (#2005)",
          "timestamp": "2026-11-19T14:25:56-03:00",
          "tree_id": "6622b5d45dae7ca7e1641107f0bcc348b803e0ad",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/306f69b26ae852eeb3e94981896a6686bbdbae90"
        },
        "date": 1795143085956,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12561448,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10187512,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12559231,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2684553,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 854158,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 226369,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 84036,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1897770,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 639226,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 69444,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12706,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1228044,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2299006,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 744622,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24228,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1264826,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41221,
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
          "id": "e9f91a9e48c17ad5023e35ddfe47b7ae4ba6ef94",
          "message": "perf(sqlite): batch pending journal cleanup (#2006)",
          "timestamp": "2026-11-19T14:50:51-03:00",
          "tree_id": "6a16a61eda9072448622be698a50025c8f75492a",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/e9f91a9e48c17ad5023e35ddfe47b7ae4ba6ef94"
        },
        "date": 1795146766771,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12568872,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10193592,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12567815,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2685449,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 854168,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 226369,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 84036,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1897770,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 644159,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 69444,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12706,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1228255,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2299006,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 744622,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24228,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1265503,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41255,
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
          "id": "f01e8be6c3dcb37c0f336f4e6bef108f5a4ac169",
          "message": "fix(signal): avoid explicit deref in identity prefetch (#2007)",
          "timestamp": "2026-11-19T14:51:16-03:00",
          "tree_id": "0f05f68c5c5b00ed0000fff3564685d6ebf1b826",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/f01e8be6c3dcb37c0f336f4e6bef108f5a4ac169"
        },
        "date": 1795148013465,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12568872,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10193592,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12567815,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2685449,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 854168,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 226369,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 84036,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1897770,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 644159,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 69444,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12706,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1228255,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2299006,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 744622,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24228,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1265503,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41255,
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
          "id": "126f4ec0483dbbdc63e091e9f716735cd2d959b8",
          "message": "perf(sqlite): batch fresh pending journal writes (#2009)",
          "timestamp": "2026-11-19T15:19:52-03:00",
          "tree_id": "3213cf738bee0d2d011084d7fc740695dce3b87e",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/126f4ec0483dbbdc63e091e9f716735cd2d959b8"
        },
        "date": 1795148685015,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12584360,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10206456,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12580919,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2687744,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 854168,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 226369,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 84036,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26149,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1897770,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 653030,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 69444,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12706,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1229909,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2299006,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 744622,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24228,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1267226,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41331,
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
          "id": "613cf09b77ad4beb397f656586ac0200390a14e2",
          "message": "perf(appstate): reuse AES decryption schedules (#2010)",
          "timestamp": "2026-11-19T15:24:37-03:00",
          "tree_id": "2c3a3c46c9e273f927daa097d79e71256d4c077d",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/613cf09b77ad4beb397f656586ac0200390a14e2"
        },
        "date": 1795152314075,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12586152,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10207544,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12585015,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2687744,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 854456,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 228847,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_appstate",
            "value": 84570,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_noise",
            "value": 26101,
            "unit": "bytes"
          },
          {
            "name": ".text waproto",
            "value": 1897770,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 653030,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 69444,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12706,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1229927,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2296781,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 744636,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24233,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1267226,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41331,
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
          "id": "cfa157dec966ced9bab712e4275b19d62efe0b1e",
          "message": "perf(appstate): reset HMAC between ltHash expansion rounds (#2011)",
          "timestamp": "2026-11-19T15:29:49-03:00",
          "tree_id": "b824d2a015f09a2f6fbc12635efaf9432a90eb42",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/cfa157dec966ced9bab712e4275b19d62efe0b1e"
        },
        "date": 1795154554863,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12586792,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10208120,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12585015,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2687744,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 854339,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 228847,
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
            "value": 1897770,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 653030,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 69444,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12706,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1229927,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2296802,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 744636,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24233,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1267226,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41331,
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
          "id": "4b0c80bc997a219587faaab7658b7c9c59350846",
          "message": "docs: pin the README quickstart to its API revision (#2012)",
          "timestamp": "2026-11-19T16:40:51-03:00",
          "tree_id": "31e7a6137a7631e94f30f6020d4a2fe76b332605",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/4b0c80bc997a219587faaab7658b7c9c59350846"
        },
        "date": 1795168590364,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12586792,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10208120,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12585015,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2687744,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 854339,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 228847,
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
            "value": 1897770,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 653030,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 69444,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12706,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1229927,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2296802,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 744636,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24233,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1267226,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41331,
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
          "id": "691bec77942955d90d0f95233a0f5b87c6fb4635",
          "message": "feat(bot): add shutdown report helpers (#2013)",
          "timestamp": "2026-11-19T16:41:16-03:00",
          "tree_id": "aabcf4803c0d828796f6d3ceff4828a0bd6ddb92",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/691bec77942955d90d0f95233a0f5b87c6fb4635"
        },
        "date": 1795168943417,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12586792,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10208120,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12585015,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2687744,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 854339,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 228847,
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
            "value": 1897770,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 653030,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 69444,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12706,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1229927,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2296802,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 744636,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24233,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1267690,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41354,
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
          "id": "c550dddc8faa04b673880537517caa8604271534",
          "message": "feat(media): add a CDN-reuse caption helper (#2014)",
          "timestamp": "2026-11-19T16:42:14-03:00",
          "tree_id": "9bd42c20861916c60c149be2ddc0ed5de785c4e2",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/c550dddc8faa04b673880537517caa8604271534"
        },
        "date": 1795169742836,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12586792,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10208120,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12585015,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2687744,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 854339,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 228847,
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
            "value": 1897770,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 653030,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_tokio_transport",
            "value": 69444,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_ureq_http_client",
            "value": 12706,
            "unit": "bytes"
          },
          {
            "name": ".text std",
            "value": 1229927,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2296802,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 744636,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24233,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1267690,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41354,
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
          "id": "063ea1a648da90e5cc30cef3f88ce73b711b7391",
          "message": "docs(bot): document the message handler context (#2017)",
          "timestamp": "2026-11-19T16:48:47-03:00",
          "tree_id": "533aa14f350429e4d2cc2f11b30ef0a9d4c13d9c",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/063ea1a648da90e5cc30cef3f88ce73b711b7391"
        },
        "date": 1795171120512,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12617384,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10236280,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12614179,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2702875,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 856745,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 228847,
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
            "value": 1897770,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 653030,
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
            "value": 1238837,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2298232,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 744957,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24235,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1273316,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41514,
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
          "id": "7210fb3dc6c76ca4c8142a00b6ac73173d13efb0",
          "message": "feat(media): support async streaming into memory (#2016)",
          "timestamp": "2026-11-19T16:48:14-03:00",
          "tree_id": "76005a9909db3c99a76f703144fc4622f1dc6c45",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/7210fb3dc6c76ca4c8142a00b6ac73173d13efb0"
        },
        "date": 1795171303686,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12617384,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10236280,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12614179,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2702875,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 856745,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 228847,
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
            "value": 1897770,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 653030,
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
            "value": 1238837,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2298232,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 744957,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24235,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1273316,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41514,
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
          "id": "1badcf59726bd7d4f5386c5abc7b5416f0bba802",
          "message": "perf(store): borrow pending inbound keys during replay (#2018)",
          "timestamp": "2026-11-19T16:49:25-03:00",
          "tree_id": "483e73dd6126894f54cbb62b524fd47e91d69e60",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/1badcf59726bd7d4f5386c5abc7b5416f0bba802"
        },
        "date": 1795171548042,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12617384,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10236280,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12614179,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2702875,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 856745,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 228847,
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
            "value": 1897770,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 653030,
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
            "value": 1238837,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2298232,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 745165,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24240,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1273316,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41514,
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
          "id": "d8c116b03c46383098c60d96a2fb3eb8045b9286",
          "message": "perf(keepalive): defer watchdog reconnect allocation (#2019)",
          "timestamp": "2026-11-19T16:50:00-03:00",
          "tree_id": "42a5561242621ce9302fbba36caf7fba62af239e",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/d8c116b03c46383098c60d96a2fb3eb8045b9286"
        },
        "date": 1795173537010,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12617512,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10236408,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12614179,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2702952,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 856745,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 228847,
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
            "value": 1897770,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 653030,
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
            "value": 1238845,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2298232,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 745165,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24240,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1273363,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41523,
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
          "id": "3a103b6ddd82fda9670e2611d01f52c612ca8c62",
          "message": "perf(receive): keep optional group admission out of reader layout (#2020)",
          "timestamp": "2026-11-19T16:50:50-03:00",
          "tree_id": "776856c9bbbb2e1636d59848eb0741d68470d48a",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/3a103b6ddd82fda9670e2611d01f52c612ca8c62"
        },
        "date": 1795173857287,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12617384,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10236280,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12614179,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2702806,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 856745,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 228847,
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
            "value": 1897770,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 653030,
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
            "value": 1238855,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2298232,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 745165,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24240,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1273408,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41530,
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
          "id": "e7fb911b097d5a17f054508207cad6012715130a",
          "message": "ci: add on-demand macOS and Windows SDK checks (#2015)",
          "timestamp": "2026-11-19T16:51:10-03:00",
          "tree_id": "ccca84adc0d08a06ef80e9c572ea9205f47b71ee",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/e7fb911b097d5a17f054508207cad6012715130a"
        },
        "date": 1795174071525,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12617384,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10236280,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12614179,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2702806,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 856745,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 228847,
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
            "value": 1897770,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 653030,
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
            "value": 1238855,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2298232,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 745165,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24240,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1273408,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41530,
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
          "id": "9cd659b1cdd2480d90b860956a7e9fbe196b47b3",
          "message": "fix(media): finalize async decryption on the blocking worker (#2021)",
          "timestamp": "2026-11-19T17:35:30-03:00",
          "tree_id": "7636ff73c2680c139b7e6ad1b7edb970b88ce068",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/9cd659b1cdd2480d90b860956a7e9fbe196b47b3"
        },
        "date": 1795180851799,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12617384,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10236152,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12614115,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2702314,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 857092,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 228847,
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
            "value": 1897770,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 653030,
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
            "value": 1238816,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2298232,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 745165,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24240,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1273494,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41537,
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
          "id": "7f2dc88e5d3134f53289811eb1f61ecb84cd004f",
          "message": "perf(send): restamp DM device memos in place (#2022)",
          "timestamp": "2026-11-19T17:36:04-03:00",
          "tree_id": "7cca8c27f014ede44e45fba923156a16879a9f7a",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/7f2dc88e5d3134f53289811eb1f61ecb84cd004f"
        },
        "date": 1795182487824,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12616872,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10235832,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12614115,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2701902,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 857092,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 228847,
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
            "value": 1897770,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 653030,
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
            "value": 1238907,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2298232,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 745165,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24240,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1273387,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41536,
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
          "id": "28927a6236bd8bbadeb6ceb56c516a4934299866",
          "message": "perf(send): skip adjacent duplicate group device fingerprints (#2023)",
          "timestamp": "2026-11-19T17:36:28-03:00",
          "tree_id": "b92260dc9b1047e167d6b65d64e434b3f6ed2ac1",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/28927a6236bd8bbadeb6ceb56c516a4934299866"
        },
        "date": 1795182687048,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12621480,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10236280,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12618235,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2702384,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 857092,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 228847,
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
            "value": 1897770,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 653030,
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
            "value": 1238907,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2298232,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 745165,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24240,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1273606,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41542,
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
          "id": "b5aaff6bfe98a84d5f092018dcbc5c8d68a756cd",
          "message": "perf(registry): resolve phone aliases without temporary strings (#2024)",
          "timestamp": "2026-11-19T17:37:01-03:00",
          "tree_id": "9ffbc9fd6389556b049b61e0068fde2ed8790b28",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/b5aaff6bfe98a84d5f092018dcbc5c8d68a756cd"
        },
        "date": 1795182712068,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12621864,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10236600,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12618307,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2702667,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 857092,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 228847,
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
            "value": 1897770,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 653030,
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
            "value": 1238907,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2298232,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 745165,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24240,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1273721,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41549,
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
          "id": "eefa0fe085570bfb4be6b26ea4fd83dd312a44a9",
          "message": "fix(proto): satisfy Clippy in the media caption helper (#2025)",
          "timestamp": "2026-11-19T17:37:32-03:00",
          "tree_id": "682a095bd61732afa2d6895b0d427664c3f434f3",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/eefa0fe085570bfb4be6b26ea4fd83dd312a44a9"
        },
        "date": 1795183006439,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12621864,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10236600,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12618307,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2702667,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 857092,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 228847,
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
            "value": 1897770,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 653030,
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
            "value": 1238907,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2298232,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 745165,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24240,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1273721,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41549,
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
          "id": "29361b1b3ac46ea6b4eed5e08d238dc4cc0d4034",
          "message": "perf(registry): prefer cached LID records before alias lookup (#2026)",
          "timestamp": "2026-11-19T17:38:11-03:00",
          "tree_id": "29446b2e457d7d0a6197ec0f036860ac159de95b",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/29361b1b3ac46ea6b4eed5e08d238dc4cc0d4034"
        },
        "date": 1795183252420,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12622888,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10237624,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12622403,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2703522,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 857092,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 228847,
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
            "value": 1897770,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 653030,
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
            "value": 1239099,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2298232,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 745165,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24240,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1273949,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41550,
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
          "id": "96205b5b151ced65d90982e6943cd6b23f0a089d",
          "message": "perf(registry): store the member index inside the group memo (#2027)",
          "timestamp": "2026-11-19T17:39:35-03:00",
          "tree_id": "900c792375c8e5bff5b7f573a10a572bc088f73d",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/96205b5b151ced65d90982e6943cd6b23f0a089d"
        },
        "date": 1795183971817,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12622760,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10237496,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12622427,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2703371,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 857092,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 228847,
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
            "value": 1897770,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 653030,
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
            "value": 1239099,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2298232,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 745165,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24240,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1273815,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41541,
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
          "id": "ba65fac9df54b5aee557bb0cfbf9bc7b3fcda05c",
          "message": "fix(send): validate group device memos after cache lookup (#2029)",
          "timestamp": "2026-11-19T17:48:59-03:00",
          "tree_id": "33d22c037d5044b16e7a0598c66912f54679ca73",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/ba65fac9df54b5aee557bb0cfbf9bc7b3fcda05c"
        },
        "date": 1795187246090,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12622760,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10237496,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12622427,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2703372,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 857092,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 228847,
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
            "value": 1897770,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 653030,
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
            "value": 1239099,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2298232,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 745165,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24240,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1273815,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41541,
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
          "id": "18b8cbf314965433ad45d87db64df8be62ea8c4b",
          "message": "perf(cache): acquire uncontended read guards directly (#2028)",
          "timestamp": "2026-11-19T17:49:22-03:00",
          "tree_id": "477e67a4df18e1c6890eba2bc2e04862d8254765",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/18b8cbf314965433ad45d87db64df8be62ea8c4b"
        },
        "date": 1795188069427,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12624808,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10239608,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12622427,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2705502,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 857092,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 228847,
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
            "value": 1897770,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 653030,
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
            "value": 1239099,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2298232,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 745165,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24240,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1274768,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41559,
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
          "id": "fcdd81b0c960cc5dd28797ad5bcd088bf6612e9f",
          "message": "perf(send): keep memo validation in the cache lookup branches (#2030)",
          "timestamp": "2026-11-19T18:06:12-03:00",
          "tree_id": "5bde19163a6f809204fd997c66088203aef81c7e",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/fcdd81b0c960cc5dd28797ad5bcd088bf6612e9f"
        },
        "date": 1795188533487,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12624936,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10239672,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12622427,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2705534,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 857092,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 228847,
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
            "value": 1897770,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 653030,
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
            "value": 1239099,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2298232,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 745165,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24240,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1274775,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41559,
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
          "id": "96ac7bfa9ca905e616325ee0e810e5dd9774fc13",
          "message": "perf(sqlite): validate pending blob type without allocating a string (#2031)",
          "timestamp": "2026-11-19T18:12:42-03:00",
          "tree_id": "346eaffa4f6b45003e873d924f9a9846f9aac8aa",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/96ac7bfa9ca905e616325ee0e810e5dd9774fc13"
        },
        "date": 1795189466278,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12620072,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10239032,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12618291,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2705534,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 857092,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 228847,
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
            "value": 1897770,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 652445,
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
            "value": 1239099,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2298214,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 745165,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24240,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1274775,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41559,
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
          "id": "eeb24dab3d095029c6b510a93a45ce3969e68145",
          "message": "perf(store): pack contiguous prekeys in memory (#2032)",
          "timestamp": "2026-11-19T18:40:23-03:00",
          "tree_id": "bb8372d39a322563052e8c62b6d621dfbee13ff9",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/eeb24dab3d095029c6b510a93a45ce3969e68145"
        },
        "date": 1795192650029,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12620072,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10239032,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12618291,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2704207,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 858419,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 228847,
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
            "value": 1897770,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 652445,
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
            "value": 1239099,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2298214,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 747547,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24310,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1274684,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41552,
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
          "id": "7c9ba5c2af02e96aa3a66e6f1e4d85c26a581753",
          "message": "bench(connected_idle): settle glibc's free lists before each maintenance sample (#2033)\n\nCo-authored-by: codspeed[bot] <117304815+codspeed[bot]@users.noreply.github.com>",
          "timestamp": "2026-11-19T19:54:56-03:00",
          "tree_id": "1f9ba2da219a3e7a9956ac5fce87337d722f76b4",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/7c9ba5c2af02e96aa3a66e6f1e4d85c26a581753"
        },
        "date": 1795195426766,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12620072,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10239032,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12618291,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2704207,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 858419,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 228847,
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
            "value": 1897770,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 652445,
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
            "value": 1239099,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2298214,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 747547,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24310,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1274684,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41552,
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
          "id": "603d20fb7a42abbe84d6fa723c888df6bb8f5fef",
          "message": "perf(store): reuse the message secret eviction map (#2035)",
          "timestamp": "2026-11-19T19:55:39-03:00",
          "tree_id": "1bdfc326bf5e3a79863c836f330f733125a318bd",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/603d20fb7a42abbe84d6fa723c888df6bb8f5fef"
        },
        "date": 1795195508994,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12620072,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10239032,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12618291,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2704207,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 858419,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 228847,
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
            "value": 1897770,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 652445,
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
            "value": 1239099,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2298214,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 746893,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24283,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1274684,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41552,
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
          "id": "fafd35c0781c34732249e2ecd47d39fe336819c7",
          "message": "perf(receive): compare message IDs first in live retention (#2036)",
          "timestamp": "2026-11-19T19:55:57-03:00",
          "tree_id": "93afe7691b179dce4989cfb7578a30420a6192c1",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/fafd35c0781c34732249e2ecd47d39fe336819c7"
        },
        "date": 1795195539560,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12620072,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10239032,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12618331,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2704182,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 858419,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 228847,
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
            "value": 1897770,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 652445,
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
            "value": 1239099,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2298214,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 746893,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24283,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1274684,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41552,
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
          "id": "da551e32b5d09fdc396f101848ada33dd1f54750",
          "message": "perf(store): release deadline scratch before grouping evictions (#2034)",
          "timestamp": "2026-11-19T19:55:21-03:00",
          "tree_id": "b12789635c6376b9fb633356dac0cf9cd80ff3fc",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/da551e32b5d09fdc396f101848ada33dd1f54750"
        },
        "date": 1795195551225,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12620072,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10239032,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12618291,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2704207,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 858419,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 228847,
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
            "value": 1897770,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 652445,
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
            "value": 1239099,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2298214,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 747551,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24310,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1274684,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41552,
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
          "id": "cfd762ee5bbb86d2c5599b3659ab48845633bbca",
          "message": "perf(receive): scope retained delivery scans to their producer (#2037)",
          "timestamp": "2026-11-19T19:59:45-03:00",
          "tree_id": "0a9fbc4c8d2b751daffff4f3a8b374970357c58f",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/cfd762ee5bbb86d2c5599b3659ab48845633bbca"
        },
        "date": 1795195585395,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12619944,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10238968,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12618331,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2704148,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 858419,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 228847,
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
            "value": 1897770,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 652445,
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
            "value": 1239099,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2298214,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 746893,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24283,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1274714,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41552,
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
          "id": "afbb026b9f4fe350cbf95ba42773d7ebb7961a50",
          "message": "perf(receive): avoid scratch allocation for shared retention metadata (#2039)",
          "timestamp": "2026-11-19T20:14:42-03:00",
          "tree_id": "d6dadee7da51411e2c106814c7d73803273bdadb",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/afbb026b9f4fe350cbf95ba42773d7ebb7961a50"
        },
        "date": 1795195602208,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12619816,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10238840,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12618331,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2703990,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 858419,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 228847,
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
            "value": 1897770,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 652445,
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
            "value": 1239099,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2298214,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 746893,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24283,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1274596,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41543,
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
          "id": "61d2b60c822267e5606ebd0e8ce3b2f0e328ed41",
          "message": "perf(receive): short-circuit retained entry comparisons by pointer (#2038)",
          "timestamp": "2026-11-19T20:00:00-03:00",
          "tree_id": "43224600f4ec9d9d0f0967436f2343d82ec4f097",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/61d2b60c822267e5606ebd0e8ce3b2f0e328ed41"
        },
        "date": 1795195603449,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12619816,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10238840,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12618331,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2703995,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 858419,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 228847,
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
            "value": 1897770,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 652445,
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
            "value": 1239099,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2298214,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 746893,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24283,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1274779,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41552,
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
          "id": "aa020cf6f4508f12acb6ff3f1ce23bfac78a7138",
          "message": "perf(receive): store singleton pending journal occurrences inline (#2040)",
          "timestamp": "2026-11-19T20:15:44-03:00",
          "tree_id": "b34c8a62506bcd206505f0c9b8ff71a57d683e6e",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/aa020cf6f4508f12acb6ff3f1ce23bfac78a7138"
        },
        "date": 1795195958710,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12626472,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10241080,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12626523,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2705134,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 858419,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 228847,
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
            "value": 1897770,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 652445,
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
            "value": 1239600,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2298810,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 746893,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24283,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1275824,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41560,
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
          "id": "dfe64826a7cdb2344bd87c8a83e9702257f028ef",
          "message": "perf(sqlite): reuse pending insert statement identity (#2042)",
          "timestamp": "2026-11-19T20:40:04-03:00",
          "tree_id": "c9e4d928de6ed0fd777a1ee71b05812da5776e01",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/dfe64826a7cdb2344bd87c8a83e9702257f028ef"
        },
        "date": 1795196572207,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12627240,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10241912,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12626499,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2706366,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 858419,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 228847,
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
            "value": 1897770,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 651994,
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
            "value": 1239636,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2298810,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 746893,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24283,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1275840,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41560,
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
          "id": "498c8f9fc40179cdc1ea2b9a4139623e07bfd6f7",
          "message": "perf(receive): reuse pending batch ID uniqueness after persistence (#2041)",
          "timestamp": "2026-11-19T20:22:21-03:00",
          "tree_id": "244310c9073a1934dd24c5ce9f0e262a3a34445a",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/498c8f9fc40179cdc1ea2b9a4139623e07bfd6f7"
        },
        "date": 1795196595871,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12627880,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10242360,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12626467,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2706366,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 858419,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 228847,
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
            "value": 1897770,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 652445,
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
            "value": 1239636,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2298810,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 746893,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24283,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1275840,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41560,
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
          "id": "f6bde6ec1d372b75b6f6b994ce4a2d2642ab1fff",
          "message": "bench(binary): batch the microsecond rows so runner CPU stops moving them (#2043)\n\nCo-authored-by: codspeed[bot] <117304815+codspeed[bot]@users.noreply.github.com>",
          "timestamp": "2026-11-19T21:34:05-03:00",
          "tree_id": "e7ff1fd16d0bcbd75990541e4ac49658c943472f",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/f6bde6ec1d372b75b6f6b994ce4a2d2642ab1fff"
        },
        "date": 1795196752188,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12627240,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10241912,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12626499,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2706366,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 858419,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 228847,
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
            "value": 1897770,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 651994,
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
            "value": 1239636,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2298810,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 746893,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24283,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1275840,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41560,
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
          "id": "b39176fe021b67cce037d082b5263f5dd0cc3754",
          "message": "perf(receive): reserve pending groups for unique message IDs (#2044)",
          "timestamp": "2026-11-19T22:15:19-03:00",
          "tree_id": "ac1b60257c1fa627590af1dca55bb0dd5e604567",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/b39176fe021b67cce037d082b5263f5dd0cc3754"
        },
        "date": 1795196910880,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12627368,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10242040,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12626499,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2706478,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 858419,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 228847,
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
            "value": 1897770,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 651994,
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
            "value": 1239636,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2298810,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 746893,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24283,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1275863,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41561,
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
          "id": "79f9987229c6361be893489d7cf75f9a656f9f13",
          "message": "perf(registry): reject topology filter misses on the first bit (#2045)",
          "timestamp": "2026-11-19T22:54:26-03:00",
          "tree_id": "729574672e0f58d0573bd16abd29eac1875ee8f4",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/79f9987229c6361be893489d7cf75f9a656f9f13"
        },
        "date": 1795197026321,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12627368,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10241912,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12626507,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2706687,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 858419,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 228847,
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
            "value": 1897770,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 651994,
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
            "value": 1239294,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2298810,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 746893,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24283,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1275865,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41562,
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
          "id": "e9ad66d5ef8f4b74b1a674ceb36e118cd8e5c6b1",
          "message": "perf(signal): box the drain commit in the batch-safe signal flush (#2046)\n\nCo-authored-by: codspeed[bot] <117304815+codspeed[bot]@users.noreply.github.com>",
          "timestamp": "2026-11-20T13:07:39-03:00",
          "tree_id": "93da05158191b6a0cd568cbb482dcb8a70e6bb6d",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/e9ad66d5ef8f4b74b1a674ceb36e118cd8e5c6b1"
        },
        "date": 1795198094638,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12625832,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10240312,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12622371,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2706254,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 858419,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 228847,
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
            "value": 1897770,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 651994,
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
            "value": 1238332,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2298575,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 746893,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24283,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1275911,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41571,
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
          "id": "84bebe3f0d410e50a7b100db541c49b0bbd9ed8d",
          "message": "bench: batch the cache-maintenance and nanosecond rows so the runner CPU stops moving them (#2047)\n\nCo-authored-by: codspeed[bot] <117304815+codspeed[bot]@users.noreply.github.com>",
          "timestamp": "2026-11-20T13:08:00-03:00",
          "tree_id": "91280f1936d56f1e1e56771793c6ee168e053119",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/84bebe3f0d410e50a7b100db541c49b0bbd9ed8d"
        },
        "date": 1795198167331,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12625832,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10240312,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12622371,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2706254,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 858419,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 228847,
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
            "value": 1897770,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 651994,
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
            "value": 1238332,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2298575,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 746893,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24283,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1275911,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41571,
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
          "id": "06e2881b6d1b9d2d271584d9ee66803cc2cd59ed",
          "message": "ci(codspeed): coalesce pending main runs (#2048)",
          "timestamp": "2026-11-20T14:04:33-03:00",
          "tree_id": "c1a311ffd2dab586923477cc554475f298ba2d07",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/06e2881b6d1b9d2d271584d9ee66803cc2cd59ed"
        },
        "date": 1795198701475,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12625832,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10240312,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12622371,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2706254,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 858419,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 228847,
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
            "value": 1897770,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 651994,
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
            "value": 1238332,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2298575,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 746893,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24283,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1275911,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41571,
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
          "id": "d3c7b579b83df5ea1e83b9d1c8a63fe366344795",
          "message": "ci: remove duplicate pending-row test run (#2049)",
          "timestamp": "2026-11-20T14:04:48-03:00",
          "tree_id": "c186e343bd50c2b95b3ba19547712f5c468458d0",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/d3c7b579b83df5ea1e83b9d1c8a63fe366344795"
        },
        "date": 1795198740337,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12625832,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10240312,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12622371,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2706254,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 858419,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 228847,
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
            "value": 1897770,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 651994,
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
            "value": 1238332,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2298575,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 746893,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24283,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1275911,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41571,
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
          "id": "a9ba47c9128b5ea931591b7c01ba55050038fe8b",
          "message": "ci: share the format and codegen runner (#2050)",
          "timestamp": "2026-11-20T14:05:05-03:00",
          "tree_id": "a003d17542a58984d97d9de37def125e8dda3027",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/a9ba47c9128b5ea931591b7c01ba55050038fe8b"
        },
        "date": 1795199047767,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12625832,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10240312,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12622371,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2706254,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 858419,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 228847,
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
            "value": 1897770,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 651994,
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
            "value": 1238332,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2298575,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 746893,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24283,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1275911,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41571,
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
          "id": "04cd630018decc812691abe99f769c332faa0a4f",
          "message": "perf(waproto): share the generated Rust syntax tree (#2051)",
          "timestamp": "2026-11-20T14:05:37-03:00",
          "tree_id": "2dde6205ebd9e83074788b67133c6707db24ee88",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/04cd630018decc812691abe99f769c332faa0a4f"
        },
        "date": 1795199332244,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12625832,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10240312,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12622371,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2706254,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 858419,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 228847,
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
            "value": 1897770,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 651994,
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
            "value": 1238332,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2298575,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 746893,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24283,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1275911,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41571,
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
          "id": "2e3d4ead9746dcfebf38c2e45178a9cd76224856",
          "message": "ci(codspeed): share one build across client benchmarks (#2053)",
          "timestamp": "2026-11-20T14:36:21-03:00",
          "tree_id": "f40dcf6cf47dce7e221c3d6b4b2524d239ccf6d4",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/2e3d4ead9746dcfebf38c2e45178a9cd76224856"
        },
        "date": 1795199387502,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12625832,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10240312,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12622371,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2706254,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 858419,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 228847,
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
            "value": 1897770,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 651994,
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
            "value": 1238332,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2298575,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 746893,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24283,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1275911,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41571,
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
          "id": "9a02f400ca3b01afb7e425910763521fdf86d19a",
          "message": "ci(wasm): run the native fixture probe without the SDK (#2054)",
          "timestamp": "2026-11-20T14:36:51-03:00",
          "tree_id": "ac6d81b356b2a78d780b6bfe6ce2c4c52ac69141",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/9a02f400ca3b01afb7e425910763521fdf86d19a"
        },
        "date": 1795199421124,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12625832,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10240312,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12622371,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2706254,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 858419,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 228847,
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
            "value": 1897770,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 651994,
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
            "value": 1238332,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2298575,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 746893,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24283,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1275911,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41571,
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
          "id": "a9c66e0ee937345bccfe135e4a995176af1588a4",
          "message": "ci: share runners for short feature checks (#2052)",
          "timestamp": "2026-11-20T14:35:38-03:00",
          "tree_id": "167e66ec849457d300b5b987dc2a089ff828bb03",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/a9c66e0ee937345bccfe135e4a995176af1588a4"
        },
        "date": 1795199423179,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12625832,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10240312,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12622371,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2706254,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 858419,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 228847,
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
            "value": 1897770,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 651994,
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
            "value": 1238332,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2298575,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 746893,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24283,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1275911,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41571,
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
          "id": "ecf3966b5098c031612ff95de7400464ddc2a289",
          "message": "ci: generate feature shards on the format runner (#2057)",
          "timestamp": "2026-11-20T14:50:02-03:00",
          "tree_id": "7cf0aa584740626e78b8d041ec8435f58839b2a4",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/ecf3966b5098c031612ff95de7400464ddc2a289"
        },
        "date": 1795199762721,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12625832,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10240312,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12622371,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2706254,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 858419,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 228847,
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
            "value": 1897770,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 651994,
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
            "value": 1238332,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2298575,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 746893,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24283,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1275911,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41571,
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
          "id": "1d3cd4bdd1b7b322c29614b304c5eef4310b8391",
          "message": "ci: reserve large Rust cache uploads for branch runs (#2055)",
          "timestamp": "2026-11-20T14:49:52-03:00",
          "tree_id": "a71dc30506d53c86e17f4c85e25613ab62405a64",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/1d3cd4bdd1b7b322c29614b304c5eef4310b8391"
        },
        "date": 1795199788118,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12625832,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10240312,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12622371,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2706254,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 858419,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 228847,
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
            "value": 1897770,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 651994,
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
            "value": 1238332,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2298575,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 746893,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24283,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1275911,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41571,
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
          "id": "5fd6aebae2523cc1b7051ac2e014d6de62f328a6",
          "message": "ci(codspeed): skip retention for unrelated workflow changes (#2056)",
          "timestamp": "2026-11-20T14:50:20-03:00",
          "tree_id": "93ff14ba638c711dd72eb6956bb3c48533a35e2b",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/5fd6aebae2523cc1b7051ac2e014d6de62f328a6"
        },
        "date": 1795200397352,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12625832,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10240312,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12622371,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2706254,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 858419,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 228847,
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
            "value": 1897770,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 651994,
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
            "value": 1238332,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2298575,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 746893,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24283,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1275911,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41571,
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
          "id": "d57f697a2d31b38e44253bbf252953fb7c172eb0",
          "message": "test(e2e): wait for mock primary history after reconnect (#2058)",
          "timestamp": "2026-11-20T15:57:50-03:00",
          "tree_id": "4deb47ed81336be2e08ce8755674ae180182ff28",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/d57f697a2d31b38e44253bbf252953fb7c172eb0"
        },
        "date": 1795201624464,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12625832,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10240312,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12622371,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2706254,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 858419,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 228847,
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
            "value": 1897770,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 651994,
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
            "value": 1238332,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2298575,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 746893,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24283,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1275911,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41571,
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
          "id": "d6068edca6e4d9f935d6a919a6f0cd7be8dad777",
          "message": "ci: keep the Android SDK when runners have enough disk space (#2059)",
          "timestamp": "2026-11-20T17:10:35-03:00",
          "tree_id": "97aa3f2f945d9b223d75a682d893227ea56e1c89",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/d6068edca6e4d9f935d6a919a6f0cd7be8dad777"
        },
        "date": 1795206512481,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12625832,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10240312,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12622371,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2706254,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 858419,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 228847,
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
            "value": 1897770,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 651994,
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
            "value": 1238332,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2298575,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 746893,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24283,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1275911,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41571,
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
          "id": "62b29685e5c1a08537f86068f76d58c5d98b9186",
          "message": "perf(appstate): keep pending sync work out of the idle worker frame (#2060)",
          "timestamp": "2026-11-20T20:31:35-03:00",
          "tree_id": "e9b964188b0d2f503a7c02b9fe033a1312005384",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/62b29685e5c1a08537f86068f76d58c5d98b9186"
        },
        "date": 1795219512134,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12625960,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10240504,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12622403,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2706331,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 858419,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 228847,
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
            "value": 1897770,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust_sqlite_storage",
            "value": 651994,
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
            "value": 1238471,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2298575,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 746893,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24283,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1275968,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41578,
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
          "id": "28ecd3a8f912149c373e40407ab9a6c5789e4107",
          "message": "perf(prekeys): keep generated prekeys packed through storage (#2061)",
          "timestamp": "2026-11-20T20:32:24-03:00",
          "tree_id": "c1951106f64e79ace111c9a15eac52fdde5618cf",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/28ecd3a8f912149c373e40407ab9a6c5789e4107"
        },
        "date": 1795219529140,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12627368,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10241144,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12626755,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2706310,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 857694,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 228847,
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
            "value": 1897770,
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
            "value": 1238472,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2298575,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 748263,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24322,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1275541,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41554,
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
          "id": "f12225730933d27de257062d8e096a588b68d8a4",
          "message": "perf(cache): share the write path for lookup maintenance (#2062)",
          "timestamp": "2026-11-20T20:33:38-03:00",
          "tree_id": "7a5b857143475ae59a1ae0b4475e1d8e8ec81ce7",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/f12225730933d27de257062d8e096a588b68d8a4"
        },
        "date": 1795221854763,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12618280,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10232184,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12618531,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2699268,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 857694,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 228847,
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
            "value": 1897770,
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
            "value": 1236507,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2298575,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 748263,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24322,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1274725,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41536,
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
          "id": "276c01cb76a23d0c35a51f90d716ddc1dd1c2465",
          "message": "perf(signal): inline field products in the X25519 ladder (#2063)",
          "timestamp": "2026-11-20T22:47:25-03:00",
          "tree_id": "863e2b8b7c652502225cb4e8630856a68a49ac92",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/276c01cb76a23d0c35a51f90d716ddc1dd1c2465"
        },
        "date": 1795226677989,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12622888,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10236728,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12622627,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2699268,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 857694,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_binary",
            "value": 112732,
            "unit": "bytes"
          },
          {
            "name": ".text wacore_libsignal",
            "value": 233438,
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
            "value": 1897770,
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
            "value": 1236507,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2298575,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 748263,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24322,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1274725,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41536,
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
          "id": "b01deb56319b97461ffeb9547301bebfdf05d084",
          "message": "perf(signal): borrow session checkouts through commit (#2064)",
          "timestamp": "2026-11-20T22:55:20-03:00",
          "tree_id": "b3c5c544cfa843f9a5e74c2368445daa176f1bee",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/b01deb56319b97461ffeb9547301bebfdf05d084"
        },
        "date": 1795227133320,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12624936,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10238904,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12622619,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2699932,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 858057,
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
            "value": 1897770,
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
            "value": 1237255,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2298575,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 748170,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24317,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1274513,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41531,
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
          "id": "492044707d702ea189e01d32a778841edcbe835d",
          "message": "bench(signal): batch classic[RootUpdate] so the runner CPU stops moving it (#2065)\n\nCo-authored-by: codspeed[bot] <117304815+codspeed[bot]@users.noreply.github.com>",
          "timestamp": "2026-11-20T23:05:09-03:00",
          "tree_id": "214fe78f547caaf2223f55cc99534968c3f01459",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/492044707d702ea189e01d32a778841edcbe835d"
        },
        "date": 1795228672197,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12624936,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10238904,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12622619,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2699932,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 858057,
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
            "value": 1897770,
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
            "value": 1237255,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2298575,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 748170,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24317,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1274513,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41531,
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
          "id": "1851635a21e9df3c95635e877376876d25ac0da8",
          "message": "perf(status): scale audience resolution and deduplication (#2066)",
          "timestamp": "2026-11-21T00:52:17-03:00",
          "tree_id": "7e421a5c9c0826a6187a39c647e302e8400d23d9",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/1851635a21e9df3c95635e877376876d25ac0da8"
        },
        "date": 1795234198423,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12624936,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10238904,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12622619,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2699932,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 858057,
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
            "value": 1897770,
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
            "value": 1237255,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2298575,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 748170,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24317,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1274513,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41531,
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
          "id": "8c5e451f790e43b1967905523a2bc636f5a91c72",
          "message": "perf(status): filter recipients before building participant nodes (#2068)",
          "timestamp": "2026-11-21T10:41:58-03:00",
          "tree_id": "befeb9276da9559487518abf8c3bc757f6ca826b",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/8c5e451f790e43b1967905523a2bc636f5a91c72"
        },
        "date": 1795269605314,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12624936,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10238904,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12622619,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2699932,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 858057,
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
            "value": 1897770,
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
            "value": 1237255,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2298575,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 747971,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24318,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1274513,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41531,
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
            "email": "97338226+skhahehe@users.noreply.github.com",
            "name": "Sarmad Durrani",
            "username": "skhahehe"
          },
          "committer": {
            "email": "noreply@github.com",
            "name": "GitHub",
            "username": "web-flow"
          },
          "distinct": true,
          "id": "53a7e99e1cfac4fcb399885dea4492ebbc8f1d35",
          "message": "feat(voip): decode MLow low-rate frames (#2067)",
          "timestamp": "2026-11-21T10:42:47-03:00",
          "tree_id": "692c4f88a1a59aacbf699d6e1b21f620cbabcdf0",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/53a7e99e1cfac4fcb399885dea4492ebbc8f1d35"
        },
        "date": 1795270065790,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12624936,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10238904,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12622619,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2699932,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 858057,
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
            "value": 1897770,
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
            "value": 1237255,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2298575,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 747971,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24318,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1274513,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41531,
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
          "id": "5744ecb6cf05c8df3b2d5e0bad3a7afe2eeaaf5c",
          "message": "perf(send): reuse sender key lookups across companion devices (#2069)",
          "timestamp": "2026-11-21T11:12:57-03:00",
          "tree_id": "472e515d7c5421bbec558bcadb55496446771ca6",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/5744ecb6cf05c8df3b2d5e0bad3a7afe2eeaaf5c"
        },
        "date": 1795270861704,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12624936,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10238968,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12622619,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2699964,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 858057,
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
            "value": 1897770,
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
            "value": 1237293,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2298575,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 747971,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24318,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1274589,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41533,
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
          "id": "fd351fa6c3975498a65acb721b3850662f8702ad",
          "message": "perf(receive): match receipt identity before upgrading weak scopes (#2070)",
          "timestamp": "2026-11-21T13:24:54-03:00",
          "tree_id": "f60dd594fb5b881124a7f69f3894987ec26905de",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/fd351fa6c3975498a65acb721b3850662f8702ad"
        },
        "date": 1795279161281,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12624936,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10239032,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12622659,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2700045,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 858057,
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
            "value": 1897770,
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
            "value": 1237293,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2298575,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 747971,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24318,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1274580,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41534,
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
          "id": "e529afde26362a4c71f3bbb051cd727dfc01b9e8",
          "message": "perf(voip): give MLow synthesis one copy per subframe layout (#2071)\n\nCo-authored-by: codspeed[bot] <117304815+codspeed[bot]@users.noreply.github.com>",
          "timestamp": "2026-11-21T13:25:12-03:00",
          "tree_id": "b15755ad5f996e7eff702f44d76525def44cadbb",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/e529afde26362a4c71f3bbb051cd727dfc01b9e8"
        },
        "date": 1795279601425,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12624936,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10239032,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12622659,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2700045,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 858057,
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
            "value": 1897770,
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
            "value": 1237293,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2298575,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 747971,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24318,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1274580,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41534,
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
          "id": "eb984fd14b835c865c2f0d487d38d33f118ba796",
          "message": "perf(store): keep disjoint prekey refills packed (#2072)",
          "timestamp": "2026-11-21T15:02:20-03:00",
          "tree_id": "3c165e4fb74a90a5e9583c6b4a0e00c608fe9f4d",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/eb984fd14b835c865c2f0d487d38d33f118ba796"
        },
        "date": 1795285142448,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12624936,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10239032,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12622659,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2700045,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 858057,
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
            "value": 1897770,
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
            "value": 1237293,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2298575,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 749073,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24342,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1274580,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41534,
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
          "id": "b834969a525753b88a4ae6f9813b93749bfe16f6",
          "message": "perf(send): inline single-device Signal plan storage (#2073)",
          "timestamp": "2026-11-21T15:02:36-03:00",
          "tree_id": "6cd86b24c06adc9f9006eea82a9045506cfc692b",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/b834969a525753b88a4ae6f9813b93749bfe16f6"
        },
        "date": 1795285982591,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12629160,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10242744,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12626699,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2700045,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 859144,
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
            "value": 1897770,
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
            "value": 1237687,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2300723,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 753038,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24393,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1278975,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41583,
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
          "id": "a85aa5caad33017b76c6138180869b25852d14da",
          "message": "perf(store): compact Signal cache removal history (#2074)",
          "timestamp": "2026-11-21T15:02:52-03:00",
          "tree_id": "4dfbadecafedca4d0cda1ba7bed3208f2d5d2630",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/a85aa5caad33017b76c6138180869b25852d14da"
        },
        "date": 1795286782438,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12628392,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10242104,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12626707,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2699771,
            "unit": "bytes"
          },
          {
            "name": ".text wacore",
            "value": 859070,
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
            "value": 1897770,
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
            "value": 1237411,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2300723,
            "unit": "bytes"
          },
          {
            "name": "llvm-lines wacore",
            "value": 753223,
            "unit": "lines"
          },
          {
            "name": "llvm-lines wacore copies",
            "value": 24398,
            "unit": "copies"
          },
          {
            "name": "llvm-lines whatsapp-rust lib",
            "value": 1279162,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41588,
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
          "id": "1b06a35eaab5e6b29ada7fc9a3030076d7b8cfba",
          "message": "Unwrap classified message bodies in both base message helpers (#2076)",
          "timestamp": "2026-11-21T20:34:18-03:00",
          "tree_id": "e6fafcc2b6f0397101dfd2cd8f2381729051f48a",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/1b06a35eaab5e6b29ada7fc9a3030076d7b8cfba"
        },
        "date": 1795307031627,
        "tool": "customSmallerIsBetter",
        "benches": [
          {
            "name": "bin size (stripped)",
            "value": 12627496,
            "unit": "bytes"
          },
          {
            "name": "bin .text",
            "value": 10241208,
            "unit": "bytes"
          },
          {
            "name": "bin allocated (text+data+bss)",
            "value": 12626691,
            "unit": "bytes"
          },
          {
            "name": ".text whatsapp_rust",
            "value": 2698718,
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
            "value": 1237411,
            "unit": "bytes"
          },
          {
            "name": ".text other deps",
            "value": 2300723,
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
            "value": 1279150,
            "unit": "lines"
          },
          {
            "name": "llvm-lines whatsapp-rust lib copies",
            "value": 41588,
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
          "id": "1fcd00c29a446341581e13ba40b3ad356e7682e6",
          "message": "fix(receive): report companion account recheck failures (#2079)",
          "timestamp": "2026-11-21T23:27:04-03:00",
          "tree_id": "ae363482effde752ab0145c5231ec536cf8d1cd6",
          "url": "https://github.com/oxidezap/whatsapp-rust/commit/1fcd00c29a446341581e13ba40b3ad356e7682e6"
        },
        "date": 1795315179444,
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
      }
    ]
  }
}