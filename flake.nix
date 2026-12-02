{
  description = "Query installed coding assistants' subscription usage limits";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs = { self, nixpkgs }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-linux"
        "x86_64-darwin"
        "aarch64-darwin"
      ];
      forAllSystems = nixpkgs.lib.genAttrs systems;
      pkgsFor = system: nixpkgs.legacyPackages.${system};

      # The same guard as scripts/build-release.sh and PKGBUILD, translated
      # for Nix: pure evaluation cannot observe the caller's environment
      # (builtins.getEnv is empty), so plain `nix build` and `nix run`
      # optimize for the building machine's CPU unconditionally — safe for
      # a flake with no binary cache, where the build machine is the run
      # machine. Under `--impure` the guard behaves exactly like the shell:
      # `RUSTFLAGS='-C target-cpu=x86-64-v3' nix build --impure` wins.
      #
      # Caveat inherent to Nix: build results are cached by input, so a
      # binary cache would substitute native builds onto machines with
      # older CPUs. Acceptable for a locally-run CLI; the --impure guard
      # is the opt-out.
      rustFlags =
        let
          callerFlags = builtins.getEnv "RUSTFLAGS";
        in
        if nixpkgs.lib.strings.hasInfix "target-cpu" callerFlags then
          callerFlags
        else
          "${callerFlags} -C target-cpu=native";
    in
    {
      packages = forAllSystems (system:
        let
          pkgs = pkgsFor system;
          vibecoderstats = pkgs.rustPlatform.buildRustPackage {
            pname = "vibecoderstats";
            version = "0.1.0";

            src = self;
            cargoLock.lockFile = ./Cargo.lock;

            # native-tls needs the system OpenSSL.
            nativeBuildInputs = [ pkgs.pkg-config ];
            buildInputs = [ pkgs.openssl ];

            buildType = "release";
            env.RUSTFLAGS = rustFlags;

            meta = {
              description = "Query installed coding assistants' subscription usage limits";
              homepage = "https://github.com/REALERvolker1/vibecoderstats";
              license = with nixpkgs.lib.licenses; [ mit asl20 ];
              mainProgram = "vibecoderstats";
              platforms = systems;
            };
          };
        in
        {
          inherit vibecoderstats;
          default = vibecoderstats;
        });

      devShells = forAllSystems (system:
        let pkgs = pkgsFor system;
        in
        {
          default = pkgs.mkShell {
            packages = with pkgs; [
              cargo
              rustc
              rustfmt
              clippy
              rust-analyzer
              pkg-config
              openssl
            ];
          };
        });

      formatter = forAllSystems (system: (pkgsFor system).nixfmt-rfc-style);
    };
}
