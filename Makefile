.PHONY: clean clean_all sign repo

PROJ_DIR := $(dir $(abspath $(lastword $(MAKEFILE_LIST))))

EXTENSION_NAME=qdrant

# Mark the extension as C_STRUCT_UNSTABLE: DuckDB 2.x requires the _init_c_api_v2 entrypoint.
# Binaries load only in the exact TARGET_DUCKDB_VERSION, not in newer DuckDB releases.
USE_UNSTABLE_C_API=1
CAPI_VERSION=2

# Target DuckDB version
TARGET_DUCKDB_VERSION=v2.0.0

all: configure debug

# Include makefiles from DuckDB
include extension-ci-tools/makefiles/c_api_extensions/base.Makefile
include extension-ci-tools/makefiles/c_api_extensions/rust.Makefile

# Build workspace libraries rather than the CI tools' Wasm example target.
IS_EXAMPLE=
ifneq ($(DUCKDB_WASM_PLATFORM),)
	TARGET_INFO=--target $(TARGET) --package qdrant_wasm
else
	TARGET_INFO+=--package qdrant
endif

configure: venv platform extension_version

debug: build_extension_library_debug build_extension_with_metadata_debug
release: build_extension_library_release build_extension_with_metadata_release

test: test_debug
test_debug: test_extension_debug
test_release: test_extension_release

clean: clean_build clean_rust
clean_all: clean_configure clean

# Signed custom extension repository. See docs/signed-repository.md.
SIGNED_EXT ?= build/release/$(EXTENSION_NAME).duckdb_extension
REPO_DIR ?= out/repository
SIGNING_KEY ?=

sign:
	@test -n "$(SIGNING_KEY)" || { echo "usage: make sign SIGNING_KEY=/path/to/private.pem"; exit 1; }
	./scripts/sign-extension.sh sign "$(SIGNED_EXT)" "$(SIGNING_KEY)"

repo:
	./scripts/build-extension-repo.sh "$(SIGNED_EXT)" "$(REPO_DIR)" \
		keys/qdrant-release.pub.pem keys/qdrant-reserve.pub.pem
