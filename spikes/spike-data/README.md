# spike-data

Shared, framework-neutral data and logic for the Phase 0 GPUI / iced spikes (docs/SPIKE.md steps 2-4).
Standalone workspace (own `Cargo.lock`), depends only on `dockyard-core`, tokio, jiff, serde_json.
No UI framework, no `rand`; everything is deterministic (SplitMix64, fixed seeds).

```toml
spike-data = { path = "../spike-data" }
```

## Store

```rust
let store = spike_data::build_store(&DataConfig::default()); // sync, ~100 ms
```
- `DataConfig::default()`: mockup fixture + 20 namespaces x 100 resources on `k8s:spike-gen`
  (2,000 resources) + 200k log lines. `tree_only()` skips logs; `logs_only()` skips the generated k8s resources.
- `store_config()` has `log_cap = 200_000` (the app default stays 20k).
- Log services live on backend `docker:spike-logs` as six containers: `LOG_SERVICES = [api, web, postgres, worker, redis, payments]`;
  `log_ids()` gives their `ResourceId`s in that order.

## Tree (`tree.rs`)
```rust
let mut tree = TreeModel::from_store(&store);
for row in tree.visible_rows() { /* Row { key, depth, label, status_text, health_class, has_children, expanded, kind } */ }
tree.toggle(key); tree.expand_all(); tree.collapse_all();
tree.select_next(); tree.select_prev();   // down / up
tree.select_parent();                      // left: collapse, else select parent
tree.expand_or_child();                    // right: expand, else select first child
tree.select(key); tree.select_index(i); tree.selected(); tree.selected_index();
tree.resource_id(key) // Option<&ResourceId> (None for backend roots and folders)
```
- `NodeKey(u32)` is Copy; `label` / `status_text` are `Arc<str>` (cheap row clones).
- Structure: backend root -> compose projects / contexts directly, other store roots in type folders;
  namespaces group children into type folders (Pods, Deployments, ...). Initially only backend roots are expanded;
  `expand_all()` gives ~2,180 rows.
- Every mutation rebuilds `visible_rows()` (about 0.04 ms release for 2,180 rows).
- `status_text`: `healthy`, `running`, `restarting`, `exited 137 (oom)`, `2/3`, `crashloop (6)`, `completed`, `""`. Folders show the child count.

## Logs (`logs.rs`)
```rust
let mut model = LogModel::from_store(&store);       // 200k rows, sorted by time
let hits: Vec<u32> = model.filter("timed out");     // case-insens. over service name + message, honours chips
model.set_service_enabled(5, false);                // service chip
let from = model.append(rows);                       // first new/moved index; == old len -> extend with filter_from
fmt_time(&row.line) // "HH:MM:SS.mmm" UTC;  level_label(&row.line) // "WARN", tag override wins
```
- `LogRow { service_idx: u8, line: LogLine }`; `model.rows()[i]`.
- Live feed (inside a tokio runtime):
  `let h = spawn_live_feed(store.clone(), 1000);` generates lines stamped `now()`, sends via `EventSink::send_lossy`
  into a channel consumed by `pump`, so `StoreChange::Logs(id)` fires. `h.abort()` stops it.
- On `StoreChange::Logs(id)`: `logs::service_index(&id)` -> service idx; collect them, then (throttled to a frame or ~10 Hz)
  `model.sync_changed(&store, &changed)` appends everything newer than the model already has.
  It compares timestamps (strictly increasing per service), so the capped ring buffer cannot confuse it.
  `Store::logs` clones a service's whole buffer, so do not call it once per notification.
  After a sync, if the returned index < old length, re-run `filter`; otherwise extend with `filter_from(q, old_len)`.

## YAML (`yaml.rs`)
```rust
let doc = compose_doc(250);   // ComposeDoc { text, hints: Vec<ServiceHint>, underline }
compose_yaml(250)             // just the text, ~5,000 lines
typing_script(&doc)           // Vec<Edit { line, col, delete, insert }>, ~145 single-char edits, apply in order
```
- `ServiceHint { name, line (0-based line of "  name:"), status_text, health_class }`.
- `Underline { line, start_col, end_col (exclusive), message }` covers `64m` on the one `mem_limit: 64m` line.
- Edits type five env entries before service #100's `depends_on:` (one char per edit, one typo deleted again).
  Positions are 0-based chars, relative to the document at the moment the edit is applied.

## Bench (`bench.rs`)
- `FrameStats::{push(Duration), push_ms, count, mean_ms, max_ms, p50, p95, p99, percentile(p)}` (nearest rank).
- `rss_mb()` (via `ps`), `BenchResult::new(framework, screen).with_stats(startup_ms, &stats)`, `.extra.insert(..)`,
  `.write(None)` -> `spikes/results/<framework>-<screen>.json`.
- `scroll_script(total_rows, viewport_rows) -> Vec<ScrollStep { index, t_ms, offset_rows }>`:
  600 steps, 60/s, constant-speed triangle (down 5 s, up 5 s). `step.first_row()` rounds.

## Checks
`cargo fmt && cargo clippy --all-targets -- -D warnings && cargo test`,
timings: `cargo test --release -- --ignored --nocapture`.
