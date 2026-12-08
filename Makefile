.PHONY: check test race vet gate demo bench fuzz throughput integration dev-integration reproducible rust-test rust-clippy rust-integration conformance cli-parity perf-rust

check: test race vet gate demo

test:
	@test -z "$$(gofmt -l -- $$(find . -name '*.go' -not -path './example/basic/.bifrost/*'))" || (gofmt -l -- $$(find . -name '*.go' -not -path './example/basic/.bifrost/*'); exit 1)
	go test ./...

race:
	go test -race ./...

vet:
	go vet ./...

demo:
	$(MAKE) -C example/app-router-demo check

gate:
	bun install --frozen-lockfile
	BIFROST_RELEASE_GATE=1 go test ./cmd/bifrost -run TestAppRouterReleaseGate -count=1

bench:
	go test -run '^$$' -bench . -benchmem ./...

fuzz:
	go test -run '^$$' -fuzz FuzzParseManifest -fuzztime=10s .
	go test -run '^$$' -fuzz FuzzDocumentPath -fuzztime=10s .
	go test -run '^$$' -fuzz FuzzRawProps -fuzztime=10s .

throughput:
	bash ./scripts/throughput.sh

integration:
	bun install --frozen-lockfile
	go run ./cmd/bifrost build ./example/basic
	go run ./cmd/bifrost build ./example/plugin
	bash ./scripts/vite-failure.sh
	bash ./scripts/cancellation-integration.sh
	bash ./scripts/integration.sh
	bash ./scripts/navigation-integration.sh
	bash ./scripts/structured-integration.sh

dev-integration:
	bash ./scripts/dev-integration.sh

reproducible:
	go run ./cmd/bifrost build ./example/basic
	cp example/basic/.bifrost/manifest.json /tmp/bifrost-manifest-1.json
	go run ./cmd/bifrost build ./example/basic
	diff -u /tmp/bifrost-manifest-1.json example/basic/.bifrost/manifest.json
	rm -f /tmp/bifrost-manifest-1.json

rust-test:
	cd rust && cargo test

rust-clippy:
	cd rust && cargo clippy --all-targets -- -D warnings

rust-integration:
	bash ./scripts/rust-integration.sh

conformance:
	go test -v -run TestConformanceSpecs .
	cd rust && cargo test --test conformance -- --nocapture

cli-parity:
	go test -v ./cmd/bifrost -run TestCLIParityGoVsRustAndCommentStripping

perf-rust:
	cd rust && BIFROST_BENCH=1 cargo test --release --test perf_baseline -- --nocapture --test-threads=1
