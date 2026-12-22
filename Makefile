CARGO ?= cargo

.PHONY: build check check-target rex-guide version

target_dir = $(or $(CARGO_TARGET_DIR),target)
# A target triple, such as x86_64-unknown-linux-musl, builds and checks that target instead of the host.
release_dir = $(target_dir)/$(if $(TARGET),$(TARGET)/)release

# Everything the package ships is staged here, so that a packaging change ships with its release once the Homebrew formula installs this package.
build:
	@case "$(OUT)" in /*) ;; *) printf '%s\n' 'Set OUT to an absolute directory to stage the package in.' >&2; exit 1;; esac
	$(CARGO) build --locked --release --target-dir "$(target_dir)" $(if $(TARGET),--target "$(TARGET)")
	mkdir -p "$(OUT)/bin" "$(OUT)/brand/logo"
	install -m 755 "$(release_dir)/rexume" "$(OUT)/bin/rexume"
	install -m 644 LICENSE README.md "$(OUT)/"
	install -m 644 brand/logo/rexume-mark-color.svg brand/logo/rexume-mark-readme.png "$(OUT)/brand/logo/"
# The package does not ship the docs README.md links to, so each relative link to a file the package lacks points at that file in the release's tag.
	base=$$($(CARGO) metadata --locked --no-deps --format-version 1 | jq -er '.packages[0] | "\(.repository)/blob/v\(.version)/"') && \
	OUT="$(OUT)" BASE="$$base" perl -i -pe 's{\]\((?![a-z]+:|#)([^)#]+)}{-e "$$ENV{OUT}/$$1" ? "]($$1" : "]($$ENV{BASE}$$1"}ge' "$(OUT)/README.md"
# cargo metadata needs every target's crates, which no build fetches; cargo-about only logs a dropped notice, such as a clarification whose checksum no longer matches, so any warning or error fails.
	$(CARGO) fetch --locked
	$(CARGO) about generate --frozen --fail --output-file "$(OUT)/LICENSE-THIRD-PARTY.md" about.hbs 2> "$(target_dir)/cargo-about.log" || { cat "$(target_dir)/cargo-about.log" >&2; exit 1; }
	@cat "$(target_dir)/cargo-about.log" >&2; ! grep -Eq 'WARN|ERROR' "$(target_dir)/cargo-about.log"

# The package version, which a release tag and its notes must match.
version:
	@$(CARGO) metadata --locked --no-deps --format-version 1 | jq -er '.packages[0].version'

# A jq filter that passes a Rex version, major.minor.patch with an optional prerelease, and fails on any other string.
rex_version_check = if test("\\A[0-9]+\\.[0-9]+\\.[0-9]+(-[0-9A-Za-z-]+(\\.[0-9A-Za-z-]+)*)?\\z") then . else error("rex_version is not a Rex version") end

# Fails when the Rex on PATH prints a guide other than the one skills/rexume/rex-guide.json records a review of, unless that Rex is older than the reviewed one. CI has no Rex, so `check` leaves it out.
# A Rex counts as older only when that is certain: a lower major.minor.patch, an earlier build on the same channel, or a preview of the reviewed release. Rex sorts a snapshot below a preview of the same version, but a snapshot can be built after that preview, so that pair, any other, and a version in another form fail the check.
rex-guide:
	@guide=$$(mktemp) && trap 'rm -f "$$guide"' EXIT && \
	rex skill show > "$$guide" && \
	sha256=$$(shasum -a 256 < "$$guide") && sha256=$${sha256%% *} && \
	version=$$(rex version --json) && version=$$(printf '%s\n' "$$version" | jq -er '.rex_version | $(rex_version_check)') && \
	reviewed=$$(jq -er '.rex_version | $(rex_version_check)' skills/rexume/rex-guide.json) && \
	recorded=$$(jq -er '.rex_guide_sha256 | if test("\\A[0-9a-f]{64}\\z") then . else error("rex_guide_sha256 is not a lowercase hex SHA-256") end' skills/rexume/rex-guide.json) && \
	if [ "$$sha256" = "$$recorded" ]; then exit 0; fi && \
	if perl -e 'my ($$local, $$reviewed) = map { [/^(\d+)\.(\d+)\.(\d+)-?(.*)/] } @ARGV; for (0 .. 2) { exit($$local->[$$_] > $$reviewed->[$$_]) if $$local->[$$_] != $$reviewed->[$$_] } exit 0 if $$local->[3] =~ /^preview\.\d+\z/ && $$reviewed->[3] eq ""; my ($$l, $$r) = map { /^([a-z]+)\.(\d+)\z/ ? [$$1, $$2] : exit 1 } $$local->[3], $$reviewed->[3]; exit !($$l->[0] eq $$r->[0] && $$l->[1] < $$r->[1])' "$$version" "$$reviewed"; then \
		printf 'Rex %s is older than Rex %s, which the guide was reviewed against, so this machine has no newer guide to compare.\n' "$$version" "$$reviewed" >&2; exit 0; \
	fi && \
	printf 'Rex %s prints a different guide from Rex %s, which the guide was reviewed against. Review it as AGENTS.md says, then record rex_version %s and rex_guide_sha256 %s.\n' "$$version" "$$reviewed" "$$version" "$$sha256" >&2 && exit 1

# The checks CI runs; cargo-deny fetches the RustSec advisory database, so this needs network access.
check:
	$(CARGO) deny --locked check
	$(CARGO) fmt --check
	$(MAKE) check-target

# The checks whose result depends on the target; CI's macOS job runs only these.
check-target:
	CARGO_BUILD_WARNINGS=deny $(CARGO) clippy --locked --all-targets $(if $(TARGET),--target "$(TARGET)")
	$(CARGO) test --locked $(if $(TARGET),--target "$(TARGET)")
