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

      # The same guard as scripts/build-release.sh and PKGBUILD: optimize
      # for the building machine's CPU unless the caller already chose one.
      # This is evaluated when the flake is invoked, so
      # `RUSTFLAGS='-C target-cpu=x86-64-v3' nix build` behaves like the
      # shell guard.
      #
      # Caveat inherent to Nix: build results are cached by input, and a
      # cached native build from one machine can be substituted onto
      # another with an older CPU. That is acceptable for a locally-run
      # CLI, and the guard is the opt-out.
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
