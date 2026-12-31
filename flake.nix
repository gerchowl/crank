{
  description = "crank production workspace (ADR-0001 §9)";
  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
    crane.url = "github:ipetkov/crane";
    rust-overlay.url = "github:oxalica/rust-overlay";
    # RustSec database for the `deny` check (ADR-0001 §9.5): pinned, so the sandbox needs no network.
    advisory-db = { url = "github:rustsec/advisory-db"; flake = false; };
  };
  outputs = { self, nixpkgs, crane, rust-overlay, advisory-db }: let
    systems = [ "aarch64-darwin" "x86_64-linux" ];
    eachSystem = nixpkgs.lib.genAttrs systems;
    # nixpkgs-unstable still ships pnpm 12.9.0, vulnerable to GHSA-jg5c-8mvg-5wph (fixed in 12.10.0, #833). Build the
    # same derivation nixpkgs uses (generic-rust.nix) at the patched release; drop this overlay once pnpm_12 >= 12.10.0.
    # package.json `packageManager` must name the same version, or pnpm tries to switch to it at run time.
    pnpmOverlay = final: prev: {
      pnpm_12 = prev.callPackage "${nixpkgs}/pkgs/development/tools/pnpm/generic-rust.nix" {
        version = "12.10.0";
        srcHash = "sha256-BVPhfF/piFt6o/okhaiopTpsOLEvuFQTBhzGMVnM/Dw=";
        cargoHash = "sha256-W1nuK1HwZZ+YbNZkVl8oTWhkszgKp6t7dSwfL++nEVw=";
      };
    };
    project = system: let
      pkgs = import nixpkgs { inherit system; overlays = [ rust-overlay.overlays.default pnpmOverlay ]; };
      inherit (pkgs) lib;
      toolchain = pkgs.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml;
      craneLib = (crane.mkLib pkgs).overrideToolchain toolchain;
      # One version, the workspace's (#428): the derivations below take it, so a release bump cannot leave them behind.
      version = (builtins.fromTOML (builtins.readFile ./Cargo.toml)).workspace.package.version;
      # The build's rev (#552): the desktop shows `<version> · <rev>` (app/src-tauri/src/version.rs), `-dirty` for a
      # dirty tree. Only the packages take it (`stamped` below): the checks build the desktop without it, so their
      # drvs depend on the sources alone and a docs-only commit leaves them cached. A source without git metadata
      # (a `path:` flake, a tarball) has no rev: its packages say `dev`, never a guessed rev, and the release
      # workflow refuses a binary without its commit's `<version> · <rev>`.
      buildRev = self.shortRev or self.dirtyShortRev or null;
      source = fileset: lib.fileset.toSource { root = ./.; inherit fileset; };
      cargoFiles = lib.fileset.difference (craneLib.fileset.commonCargoSources ./.) ./crates/crank-fec/fuzz;
      rustFiles = lib.fileset.unions [ cargoFiles ./crates/crank-ble/proptest-regressions ./crates/crank-store/migrations ./crates/crank-store/tests/fixtures ./app/src-tauri/tests/fixtures ./crates/crank-fec/tests/fixtures ./crates/crank-engine/tests/fixtures (lib.fileset.fileFilter (f: f.hasExt "fecap") ./docs/hil/captures) ./clippy.toml ./.config/nextest.toml ./crates/crank-domain/tests/vectors ./crates/crank-domain/tests/fixtures ./crates/crank-core/tests/fixtures ./docs/adr/models/fixtures/gpx-elevation-samples.csv ./crates/crank-domain/DIVERGENCES.md ./docs/hil/part-b-runbook.md ./scripts/relocate-tauri-permissions.py ./spec/knowledge-pack/rules.md ./.github/ISSUE_TEMPLATE/bug.yml
        ./app/src-tauri/tauri.conf.json ./app/src-tauri/capabilities ./app/src-tauri/Info.plist ./app/src-tauri/icons ];
      frontendSrc = source (lib.fileset.unions [
        (lib.fileset.difference ./app ./app/src-tauri) ./shared ./assets/brand
        # The start screen paints the brand's F · Spin-up (#552); pnpm needs the workspace member's package.json beside it.
        ./design/brand/src ./design/brand/package.json
        ./crates/crank-domain/tests/vectors ./crates/crank-domain/tests/fixtures ./crates/crank-core/tests/fixtures
        ./package.json ./pnpm-lock.yaml ./pnpm-workspace.yaml ]);
      pnpmDeps = pkgs.fetchPnpmDeps {
        pname = "crank"; src = frontendSrc; pnpm = pkgs.pnpm_12;
        # pnpm 12 --force still filters optional dependencies by host platform.
        # Fetch both supported targets so one hash works on macOS and Linux. The platform-list form (pnpm >= 12.5)
        # prepares exactly these two; the os/cpu mapping would fetch their cross product (4 targets, #64).
        prePnpmInstall = ''pnpm config set --location=project --json supportedArchitectures '["darwin-arm64","linux-x64"]' '';
        # pnpm leaves an empty v11/links directory on macOS but not Linux.
        # Empty store directories carry no cache data; normalize before packing.
        postInstall = ''find "$storePath" -type d -empty -delete'';
        fetcherVersion = 4; hash = "sha256-BCYcAGWD+W7excINIkIJLznbOlilxbRp2V8NI3+A1dE=";
      };
      frontend = name: command: pkgs.stdenvNoCC.mkDerivation {
        pname = name; inherit version; src = frontendSrc;
        inherit pnpmDeps;
        nativeBuildInputs = [ pkgs.nodejs pkgs.pnpm_12 pkgs.pnpmConfigHook ];
        buildPhase = command;
        installPhase = "mkdir -p $out; cp -r app/dist/. $out/";
      };
      appDist = frontend "crank-app-dist" "pnpm -C app build";
      # The design harness's browser (#457): nixpkgs' Chromium for the Playwright release @playwright/test is pinned to.
      playwrightBrowsers =
        assert lib.assertMsg ((lib.importJSON ./app/package.json).devDependencies."@playwright/test" == pkgs.playwright-driver.version)
          "app/package.json pins @playwright/test to a version other than nixpkgs' playwright-driver ${pkgs.playwright-driver.version}";
        pkgs.playwright-driver.browsers.override { withFirefox = false; withWebkit = false; withFfmpeg = false; };
      playwrightEnv = { PLAYWRIGHT_BROWSERS_PATH = playwrightBrowsers; PLAYWRIGHT_SKIP_VALIDATE_HOST_REQUIREMENTS = "1"; };
      # The design harness (#457) in the build sandbox: headless Chromium, no system fonts (only the bundled faces).
      # The check compares against the committed screenshots; `design-screenshots` (#459) renders them afresh, into
      # an empty directory so a renamed fixture leaves no PNG behind, and outputs them for `just design update`.
      designHarness = name: command: install: (frontend name "HOME=$TMPDIR ${command}").overrideAttrs (playwrightEnv // {
        FONTCONFIG_FILE = pkgs.makeFontsConf { fontDirectories = [ ]; };
        installPhase = install;
      });
      cargoVendorDir = craneLib.vendorCargoDeps { cargoLock = ./Cargo.lock; };
      # tauri-plugin-wdio-webdriver 1.5.0 omits permissions/autogenerated/reference.md. Its build script
      # (tauri_plugin::Builder) writes generated files next to the manifest, which is read-only in the Nix
      # vendor tree; the builder skips a write whose bytes already match, so supplying that one file makes
      # the unmodified crate build (#241). The vendor dir is used by the e2e package only (#233): every other
      # build keeps the plain one and never compiles the plugin. Only that crate is overridden. Upstream
      # report webdriverio/desktop-mobile#730; see nix/patches/README.md.
      cargoVendorDirE2e = craneLib.vendorCargoDeps {
        cargoLock = ./Cargo.lock;
        overrideVendorCargoPackage = p: drv:
          if p.name == "tauri-plugin-wdio-webdriver"
          then assert lib.assertMsg (p.version == "1.5.0")
            "tauri-plugin-wdio-webdriver ${p.version}: the reference.md workaround is pinned to 1.5.0; re-check upstream and see nix/patches/README.md";
          drv.overrideAttrs (_: {
            postPatch = ''
              install -Dm644 ${./nix/patches/tauri-plugin-wdio-webdriver/reference.md} permissions/autogenerated/reference.md
            '';
          })
          else drv;
      };
      common = {
        pname = "crank"; inherit version; src = source rustFiles;
        inherit cargoVendorDir;
        strictDeps = true;
        nativeBuildInputs = [ pkgs.pkg-config ];
        buildInputs = lib.optionals pkgs.stdenv.hostPlatform.isLinux [
          pkgs.webkitgtk_4_1 pkgs.gtk3 pkgs.libsoup_3 pkgs.openssl pkgs.dbus ];
        # Rust checks share crane's default release-profile artifacts.
        cargoExtraArgs = "--workspace --locked";
      };
      cargoArtifacts = craneLib.buildDepsOnly (common // { src = source cargoFiles; });
      rustCheck = common // {
        inherit cargoArtifacts;
        nativeBuildInputs = common.nativeBuildInputs ++ [ pkgs.python3 ];
        postConfigure = "python3 scripts/relocate-tauri-permissions.py";
      };
      desktop = features: craneLib.buildPackage (rustCheck // {
        cargoVendorDir = if lib.hasInfix "e2e" features then cargoVendorDirE2e else cargoVendorDir;
        pname = "crank-desktop"; cargoExtraArgs = "--locked -p crank-desktop --bin crank-desktop --features custom-protocol${features}";
        doCheck = false;
        preBuild = ''export TAURI_CONFIG='{"build":{"frontendDist":"${appDist}"}}' '';
      });
      # The desktop binary must carry the exact `<version> · <rev>` it will show (#552): version.rs compiles it in
      # as one constant (#659), so it is a contiguous string in the binary; a miss names what it looked for.
      labelled = label: drv: drv.overrideAttrs (old: {
        postInstall = (old.postInstall or "") + ''
          grep -aqF ${lib.escapeShellArg label} $out/bin/crank-desktop || {
            echo "error: $out/bin/crank-desktop lacks the version string (#552, #659):" ${lib.escapeShellArg label} >&2
            exit 1
          }
        '';
      });
      # A desktop package with `rev` compiled in, checked for the exact string it will show.
      stampedWith = rev: drv: labelled "${version} · ${rev}" (drv.overrideAttrs { CRANK_BUILD_REV = rev; });
      # The packages take this build's rev; a source without one builds the `dev` fallback, checked the same way.
      stamped = drv: if buildRev == null then labelled "${version} · dev" drv else stampedWith buildRev drv;
      cli = craneLib.buildPackage (rustCheck // {
        pname = "crank-cli"; cargoExtraArgs = "--locked -p crank-cli"; doCheck = false;
      });
      # ADR-0001 §9.3: file layout only. Tauri's bundler and codesign do not run in the
      # sandbox; `just bundle` copies this to ~/Applications and signs it with nix-tcc.
      # The Darwin stdenv links libiconv from the store; macOS ships the same library (install name
      # /usr/lib/libiconv.2.dylib, compatibility 7.0.0, in the dyld shared cache), so the load command is
      # pointed at it and the app no longer depends on a store path that a GC can remove (#413). That is
      # a rewrite, not a bundled copy: nothing extra to sign and Apple patches the system one. Rewriting
      # invalidates the linker's ad-hoc signature, so the binary is re-signed ad hoc here (arm64 refuses
      # to run unsigned code); `just bundle` replaces that signature with the nix-tcc one. The
      # `bundle-no-nix-store` check fails if any Mach-O (also an unexpected library) still names the store.
      crankAppOf = desktopDrv: pkgs.runCommand "crank-app" { nativeBuildInputs = [ pkgs.cctools pkgs.darwin.sigtool ]; } ''
        app=$out/crank.app/Contents
        mkdir -p $app/MacOS $app/Resources
        install -m755 ${desktopDrv}/bin/crank-desktop $app/MacOS/crank-desktop
        install -m755 ${cli}/bin/crank $app/MacOS/crank
        for bin in $app/MacOS/*; do
          otool -L "$bin" | awk '/^\t\/nix\/store\/.*-libiconv-.*\/libiconv\.2\.dylib /{print $1}' | while read -r lib; do
            install_name_tool -change "$lib" /usr/lib/libiconv.2.dylib "$bin"
          done
          codesign -f -s - "$bin"
        done
        install -m644 ${./app/src-tauri/icons/icon.icns} $app/Resources/icon.icns
        install -m644 ${./app/src-tauri/Info.plist} $app/Info.plist
      '';
      # deny.toml (root) and deny-fuzz.toml (fuzz workspace, #199) stay the policy files; Nix only injects
      # where the database lives. cargo-deny needs a git checkout it can lock, so the pinned input is
      # copied into one at build time.
      denyConfigFor = policy: (pkgs.formats.toml { }).generate "deny.toml" (let cfg = builtins.fromTOML (builtins.readFile policy); in
        cfg // { advisories = cfg.advisories // { db-path = "@advisoryDbRoot@"; }; });
      # RustSec advisories run offline against the pinned `advisory-db` input (ADR-0001 §9.5, #124).
      # The directory name is cargo-deny's hash of the default db URL (see AGENTS.md).
      denyCheck = { pname, src, cargoDenyChecks, policy ? ./deny.toml, manifest ? "Cargo.toml", cargoVendorDir ? null }:
        craneLib.cargoDeny ({
          inherit pname; inherit version; inherit src cargoDenyChecks;
          cargoDenyExtraArgs = "--offline --manifest-path ${manifest} --config $TMPDIR/deny.toml";
          nativeBuildInputs = [ pkgs.git ];
          preBuild = ''
            export advisoryDbRoot=$TMPDIR/advisory-dbs
            db=$advisoryDbRoot/advisory-db-3157b0e258782691
            mkdir -p $db && cp -R ${advisory-db}/. $db && chmod -R u+w $db
            substitute ${denyConfigFor policy} $TMPDIR/deny.toml --subst-var advisoryDbRoot
            export GIT_AUTHOR_NAME=nix GIT_AUTHOR_EMAIL=nix@invalid GIT_COMMITTER_NAME=nix GIT_COMMITTER_EMAIL=nix@invalid
            export GIT_AUTHOR_DATE="@${toString advisory-db.lastModified}" GIT_COMMITTER_DATE="@${toString advisory-db.lastModified}"
            git -C $db init -q && git -C $db add -A && git -C $db commit -q -m pinned
          '';
        } // lib.optionalAttrs (cargoVendorDir != null) { inherit cargoVendorDir; });
      checks = {
        # The unstamped build carries the `dev` fallback; `build-stamped` takes the packages' stamping path with a
        # fixed rev (#659), so CI exercises it on every run while the checks stay independent of the commit.
        build = labelled "${version} · dev" (desktop "");
        build-stamped = stampedWith "0000000" (desktop "");
        # The e2e package must keep building where CI runs (ADR-0001 §8.3, #35); the harness itself is `just e2e`.
        build-e2e = desktop ",e2e";
        fmt = craneLib.cargoFmt { pname = "crank"; inherit version; src = source cargoFiles; };
        clippy = craneLib.cargoClippy (rustCheck // { cargoClippyExtraArgs = "--features crank-ble/replay,crank-ble/hil --all-targets -- -D warnings"; });
        nextest = craneLib.cargoNextest (rustCheck // { cargoNextestExtraArgs = "--features crank-ble/replay,crank-ble/hil"; });
        doctest = craneLib.cargoDocTest rustCheck;
        # crank-engine's dev-dependency on itself enables its `specta` feature in every test
        # build (#271), which hides the plain build; this check compiles the library alone (#252).
        # crank-engine declares no default features, so no feature flag is needed (#293).
        engine-no-features = craneLib.mkCargoDerivation (rustCheck // {
          buildPhaseCargoCommand = "cargo check --locked -p crank-engine";
          doInstallCargoArtifacts = false; installPhase = "touch $out";
        });
        doc = craneLib.cargoDoc (rustCheck // { RUSTDOCFLAGS = "-D warnings"; });
        deny = denyCheck {
          pname = "crank";
          src = source cargoFiles;
          cargoDenyChecks = "advisories bans licenses sources -A index-failure";
          # Yanked releases need the crates.io index, which the sandbox cannot reach: that
          # lint is silenced here and enforced by .github/workflows/advisories.yml (#181).
        };
        # crates/crank-fec/fuzz is its own workspace (dev-only, never shipped) with its own lockfile, so the
        # root `deny` never sees it. Same offline advisory gate, advisories only: bans/licenses/sources
        # are policy for shipped code and the fuzz workspace's libfuzzer-sys tree is not (#185).
        deny-fuzz = denyCheck {
          pname = "crank-fec-fuzz";
          src = source (lib.fileset.unions [ ./Cargo.toml ./crates/crank-fec/Cargo.toml ./crates/crank-fec/src
            ./crates/crank-fec/fuzz/Cargo.toml ./crates/crank-fec/fuzz/Cargo.lock ./crates/crank-fec/fuzz/fuzz_targets ]);
          cargoVendorDir = craneLib.vendorCargoDeps { cargoLock = ./crates/crank-fec/fuzz/Cargo.lock; };
          cargoDenyChecks = "advisories -A index-failure";
          policy = ./deny-fuzz.toml;
          manifest = "crates/crank-fec/fuzz/Cargo.toml";
        };
        bindings-drift = craneLib.mkCargoDerivation (rustCheck // {
          src = source (lib.fileset.unions [ rustFiles ./app/src/bindings.ts ]);
          buildPhaseCargoCommand = ''
            bindingsDir=$(mktemp -d)
            cargo run --release --locked -p crank-desktop --bin export-bindings -- "$bindingsDir/bindings.ts"
            diff -u app/src/bindings.ts "$bindingsDir/bindings.ts"
          '';
          doInstallCargoArtifacts = false; installPhase = "touch $out";
        });
        deps-edges = craneLib.mkCargoDerivation (rustCheck // {
          src = source (lib.fileset.unions [ rustFiles ./scripts/deps-edges.py ]);
          nativeBuildInputs = common.nativeBuildInputs ++ [ pkgs.python3 ];
          buildPhaseCargoCommand = ''
            productionMetadata=$(mktemp)
            cargo metadata --locked --format-version 1 --features crank-desktop/custom-protocol > "$productionMetadata"
            cargo metadata --locked --format-version 1 --all-features | python3 scripts/deps-edges.py "$productionMetadata"
          '';
          doInstallCargoArtifacts = false; installPhase = "touch $out";
        });
        scales-parity = craneLib.mkCargoDerivation (rustCheck // {
          src = source (lib.fileset.unions [ rustFiles
            (lib.fileset.difference ./app ./app/src-tauri) ./shared
            ./package.json ./pnpm-lock.yaml ./pnpm-workspace.yaml ]);
          inherit pnpmDeps;
          nativeBuildInputs = rustCheck.nativeBuildInputs ++ [ pkgs.nodejs pkgs.pnpm_12 pkgs.pnpmConfigHook ];
          buildPhaseCargoCommand = ''
            cargo run --release --locked -p crank-domain --example export_scale_edges > "$TMPDIR/rust-edges.json"
            CRANK_SCALE_EDGES="$TMPDIR/rust-edges.json" pnpm -C app exec vitest run tests/scales-parity.test.ts
          '';
          doInstallCargoArtifacts = false; installPhase = "touch $out";
        });
        # The Tauri icon set must be the output of `just icons` for the committed /C/ mark (#121).
        icons-drift = pkgs.runCommand "icons-drift" { nativeBuildInputs = [ pkgs.python3 ]; } ''
          cp -r ${source (lib.fileset.unions [ ./scripts/icons.py ./assets/icon/icon-1024.png ./app/src-tauri/icons ])} src
          cd src && python3 -I scripts/icons.py check
          touch $out
        '';
        # Public-repo hygiene (#122, #146): no internal hostnames or absolute home paths.
        public-hygiene = pkgs.runCommand "public-hygiene" { } ''
          sh ${./scripts/check-public-hygiene.sh} ${source (lib.fileset.gitTracked ./.)}
          touch $out
        '';
        # Window config follows DESIGN §8 (#123); every package.json is Apache-2.0 (#125).
        window-config = pkgs.runCommand "window-config" { nativeBuildInputs = [ pkgs.python3 ]; } ''
          python3 ${./scripts/check-window-config.py} ${source (lib.fileset.unions [ ./docs/design/DESIGN.md ./docs/design/sizes.json ./app/src-tauri/tauri.conf.json ])}
          touch $out
        '';
        # Regression test: the window-config check must fail on mismatched sources (#170).
        window-config-test = pkgs.runCommand "window-config-test" { nativeBuildInputs = [ pkgs.python3 ]; } ''
          python3 ${./scripts/test-window-config.py} ${source (lib.fileset.unions [ ./docs/design/DESIGN.md ./docs/design/sizes.json ./app/src-tauri/tauri.conf.json ])} ${./scripts/check-window-config.py}
          touch $out
        '';
        # DESIGN §18.2's ride state lane rows sum to the 150 px band at both viewports, and #536 / #438 item 3 are superseded (#584).
        design-lane = pkgs.runCommand "design-lane" { nativeBuildInputs = [ pkgs.python3 ]; } ''
          python3 -I ${./scripts/check-design-lane.py} ${source (lib.fileset.unions [ ./docs/design/DESIGN.md ])}
          touch $out
        '';
        design-lane-test = pkgs.runCommand "design-lane-test" { nativeBuildInputs = [ pkgs.python3 ]; } ''
          python3 -I ${./scripts/test-check-design-lane.py} ${source (lib.fileset.unions [ ./docs/design/DESIGN.md ])} ${./scripts/check-design-lane.py}
          touch $out
        '';
        package-licenses = pkgs.runCommand "package-licenses" { nativeBuildInputs = [ pkgs.python3 ]; } ''
          python3 ${./scripts/check-licenses.py} ${source (lib.fileset.intersection (lib.fileset.gitTracked ./.) (lib.fileset.fileFilter (f: f.name == "package.json") ./.))}
          touch $out
        '';
        # Executable model of the trainer-following machine (ADR-0002 §4.4.1, #54), and the
        # committed fixture crank-engine's refinement test reads (#218): it must equal the model's output.
        following-model = pkgs.runCommand "following-model" { nativeBuildInputs = [ pkgs.python3 ]; } ''
          python3 ${./docs/adr/models/trainer_following.py} ${./docs/adr/0002-ble-trainer.md} ${./crates/crank-engine/tests/fixtures/following.json}
          touch $out
        '';
        # FMEA rows: schema, guards, table rendered from the TOML (#255); a missing cited test only
        # warns here, `just fmea` (--strict) fails on it.
        fmea = pkgs.runCommand "fmea" { nativeBuildInputs = [ pkgs.python3 ]; } ''
          cp -r ${source (lib.fileset.unions [ ./docs/safety (lib.fileset.fileFilter (f: f.hasExt "rs" || f.hasExt "py") ./crates) ])} src
          python3 src/docs/safety/check_fmea.py src
          touch $out
        '';
        # e2e.sh's run-dir pruning must survive zero, one and many prior runs under `set -euo pipefail` (#233).
        e2e-prune = pkgs.runCommand "e2e-prune" { } ''
          cp -r ${source (lib.fileset.unions [ ./scripts/e2e-lib.sh ./scripts/test-e2e-prune.sh ])} src
          cd src && bash scripts/test-e2e-prune.sh
          touch $out
        '';
        # `just test-changed`: file -> crate -> reverse-dependency mapping (#371).
        test-changed-test = pkgs.runCommand "test-changed-test" { nativeBuildInputs = [ pkgs.python3 pkgs.git ]; } ''
          cp -r ${source (lib.fileset.unions [ ./scripts/test-changed.py ./scripts/test-test-changed.py ])} src
          cd src && python3 -I scripts/test-test-changed.py
          touch $out
        '';
        # App comments cite Rust as `file.rs symbol (~line)`, never a bare line number (#391).
        rust-citations = pkgs.runCommand "rust-citations" { nativeBuildInputs = [ pkgs.python3 ]; } ''
          python3 -I ${./scripts/check-rust-citations.py} ${source (lib.fileset.unions [ (lib.fileset.fileFilter (f: lib.any f.hasExt [ "ts" "tsx" "md" "css" "html" ]) ./app) (lib.fileset.fileFilter (f: f.hasExt "rs") ./crates) (lib.fileset.fileFilter (f: f.hasExt "rs") ./app/src-tauri) ])}
          touch $out
        '';
        rust-citations-test = pkgs.runCommand "rust-citations-test" { nativeBuildInputs = [ pkgs.python3 ]; } ''
          cp -r ${source (lib.fileset.unions [ ./scripts/check-rust-citations.py ./scripts/test-check-rust-citations.py ])} src
          cd src && python3 -I scripts/test-check-rust-citations.py
          touch $out
        '';
        # The Cargo, tauri.conf.json and package.json versions agree (#428); its tests run on a scratch tree.
        release-versions = pkgs.runCommand "release-versions" { nativeBuildInputs = [ pkgs.python3 ]; } ''
          python3 -I ${./scripts/release-version.py} --root ${source (lib.fileset.unions [ ./Cargo.toml ./app/src-tauri/tauri.conf.json ./app/src-tauri/Info.plist (lib.fileset.intersection (lib.fileset.gitTracked ./.) (lib.fileset.fileFilter (f: f.name == "package.json") ./.)) ])} check
          touch $out
        '';
        release-versions-test = pkgs.runCommand "release-versions-test" { nativeBuildInputs = [ pkgs.python3 ]; } ''
          cp -r ${source (lib.fileset.unions [ ./scripts/release-version.py ./scripts/test-release-version.py ])} src
          cd src && python3 -I scripts/test-release-version.py
          touch $out
        '';
        npm-licenses-test = pkgs.runCommand "npm-licenses-test" { nativeBuildInputs = [ pkgs.python3 ]; } ''
          cp -r ${source (lib.fileset.unions [ ./scripts/check-npm-prod-licenses.py ./scripts/test-check-npm-prod-licenses.py ])} src
          cd src && python3 scripts/test-check-npm-prod-licenses.py
          touch $out
        '';
      } // lib.optionalAttrs pkgs.stdenv.hostPlatform.isDarwin {
        # just bundle is macOS-only (ADR-0001 §9.3): exercise its atomic install against a temp target (#165).
        install-app = pkgs.runCommand "install-app" { nativeBuildInputs = [ pkgs.python3 ]; } ''
          cp -r ${source (lib.fileset.unions [ ./scripts/install-app.sh ./scripts/test-install-app.sh ])} src
          cd src && bash scripts/test-install-app.sh
          touch $out
        '';
        # No Mach-O of the built bundle may load from /nix/store (#413); the script is the same one the docs name.
        bundle-no-nix-store = pkgs.runCommand "bundle-no-nix-store" { nativeBuildInputs = [ pkgs.cctools ]; } ''
          bash ${./scripts/check-bundle-no-nix-store.sh} ${crankAppOf checks.build}/crank.app
          touch $out
        '';
      } // {
        # Production npm tree (bundled into the app) against the licence allow-list (#233).
        npm-prod-licenses = (frontend "npm-prod-licenses"
          "pnpm -C app licenses list --prod --json | python3 ${./scripts/check-npm-prod-licenses.py}").overrideAttrs (old: {
            nativeBuildInputs = old.nativeBuildInputs ++ [ pkgs.python3 ];
            installPhase = "touch $out";
          });
      } // lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
        # The design harness (#457): layout audit + axe on every fixture, against the committed baseline. Linux only:
        # Chromium headless in the build sandbox; the browser stands in for WKWebView (`just e2e` tests the real app).
        # On x86_64-linux it also holds the visual baselines (#459, app/e2e/design/screenshots/linux/).
        app-e2e-design = designHarness "app-e2e-design" "pnpm -C app exec playwright test" "touch $out";
      } // lib.genAttrs [ "app-typecheck" "app-lint" "app-test" "shared-test" "shared-typecheck" "vectors-drift" ] (name:
        (frontend name (if name == "shared-test" then "pnpm -C shared test"
          else if name == "shared-typecheck" then "pnpm -C shared typecheck"
          else if name == "vectors-drift" then "pnpm -C shared exec vitest run scripts"
          else "pnpm -C app ${lib.removePrefix "app-" name}" )).overrideAttrs {
            installPhase = "touch $out";
          });
    in {
      inherit checks;
      packages = { app-dist = appDist; crank-desktop = stamped (desktop "");
        crank-desktop-e2e = stamped (desktop ",e2e");
        crank-cli = cli;
      } // lib.optionalAttrs pkgs.stdenv.hostPlatform.isDarwin { crank-app = crankAppOf (stamped (desktop "")); }
        // lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
          design-screenshots = designHarness "design-screenshots"
            "rm -rf app/e2e/design/screenshots && pnpm -C app exec playwright test --grep ' screenshot$' --update-snapshots=all"
            "cp -r app/e2e/design/screenshots/linux $out";
        };
      devShells.fuzz = pkgs.mkShell {
        packages = [ (pkgs.rust-bin.selectLatestNightlyWith (t: t.minimal.override {
          extensions = [ "rust-src" ];
        })) pkgs.cargo-fuzz ];
      };
      devShells.default = craneLib.devShell (playwrightEnv // {
        inputsFrom = [ (desktop "") ];
        packages = [ toolchain pkgs.nodejs pkgs.pnpm_12 pkgs.just pkgs.cargo-nextest
          pkgs.cargo-deny pkgs.cargo-fuzz pkgs.python3 pkgs.prek ]
          # `hil_fec check11d` switches the host's Bluetooth off and on (#806).
          ++ pkgs.lib.optionals pkgs.stdenv.hostPlatform.isDarwin [ pkgs.blueutil ];
      });
    };
  in {
    checks = eachSystem (system: (project system).checks);
    packages = eachSystem (system: (project system).packages);
    devShells = eachSystem (system: (project system).devShells);
  };
}
