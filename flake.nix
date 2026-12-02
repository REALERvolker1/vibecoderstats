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

            # Portable by design: nix results are cached and substituted,
            # so unlike scripts/build-release.sh and PKGBUILD (which build
            # on the machine that runs the binary) this one never pins the
            # build CPU. Callers can still override the profile with
            # overrideAttrs if they want native.
            buildType = "release";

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
