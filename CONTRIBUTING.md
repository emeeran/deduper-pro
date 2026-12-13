# Contributing

Thanks for helping. Deduper deletes and moves people's files, so the bar for changes that touch
files is high; everything else is easy to change.

## Getting set up

```sh
sudo apt install build-essential libgtk-4-dev libadwaita-1-dev libchromaprint-tools ffmpeg poppler-utils libheif-examples
make            # release build
make test       # core tests, including the safety invariants
make e2e        # CLI and app end-to-end (the app suite needs xvfb, xdotool, imagemagick, at-spi2-core, python3-pyatspi)
make lint       # rustfmt and clippy, as CI runs them
```

## Rules for changes

- **File-changing logic goes in `deduper-core`**, behind `plan::build_plan` and `exec::execute`.
  Front ends never move or delete files themselves.
- **Keep the invariants**: one copy per group survives, protected folders are never changed,
  only byte-identical files can be deleted, linked or cloned, every change is journalled before
  it happens and can be undone where the action allows. Add a test in
  `crates/deduper-core/tests/safety.rs` for any new action or rule.
- **No network access**, no telemetry. New external tools run as separate programs found on PATH
  (see `similar/tools.rs`) so the binaries stay small.
- Bump `DOC_VERSION` / `PHOTO_VERSION` in `cache.rs` when document / photo fingerprints change
  meaning, `ALGO_VERSION` for any other fingerprint.
- Changing a detector: run `scripts/eval_photos.py` / `scripts/eval_docs.py` on real files before
  and after, and quote both.
- Run `make lint` and `make test` before sending a change; run `make e2e` when you touch the app
  or the CLI.

## Good first contributions

- Wrap more interface strings in `tr("…")` and add a translation (see `po/README.md`).
- More file formats for the document and photo detectors.
- Benchmarks on real libraries (`scripts/bench.sh`) and accuracy reports (`scripts/eval.py`).

By contributing you agree that your work is licensed as MIT OR Apache-2.0, like the rest of the
project, and you agree to follow the [Code of Conduct](CODE_OF_CONDUCT.md).
