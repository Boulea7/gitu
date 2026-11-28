.PHONY: *

test:
	cargo insta test --unreferenced reject
	cargo bench --no-run
	cargo clippy -- -Dwarnings
	cargo fmt --check

test-depend:
	cargo install cargo-insta || true

# Records each difftastic fixture's difft.json as the difftastic on PATH prints it.
record-difftastic-fixtures:
	for dir in src/tests/fixtures/difftastic/*/; do \
		(cd "$$dir" && DFT_UNSTABLE=yes difft --display=json old.rs new.rs > difft.json) || exit 1; \
	done

bump-version:
	next=$$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n1 | awk -F. '{print $$1"."$$2"."$$3+1}') && \
	perl -pi -e 'if (!$$d && s/^version = "[^"]+"/version = "'$$next'"/) { $$d = 1 }' Cargo.toml && \
	cargo build --release && \
	git commit -m "v$$next" Cargo.toml Cargo.lock

DELTA ?= /Users/dan/worktrees/delta/gitu/delta
EVERY ?= 1

# Benches commits from HEAD backward (skipping cached results), then opens the chart.
bench-startup-chart:
	open $$(benches/startup/bench-history --delta $(DELTA) --every $(EVERY) | tail -n1)

upload-binary:
	gh release view tui-test --repo dandavison/delta-maintenance > /dev/null 2>&1 || \
	gh release create tui-test --repo dandavison/delta-maintenance --prerelease --title "delta tui test build" --notes ""
	gh release upload tui-test ~/src/delta/target/release/delta --repo dandavison/delta-maintenance --clobber
