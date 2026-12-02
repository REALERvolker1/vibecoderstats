# Maintainer: REALERvolker1 <73304952+REALERvolker1@users.noreply.github.com>
pkgname=vibecoderstats-git
pkgver=0.1.0.r0
pkgrel=1
pkgdesc="Query installed coding assistants' subscription usage limits"
arch=('x86_64' 'aarch64')
url="https://github.com/REALERvolker1/vibecoderstats"
license=('MIT OR Apache-2.0')
makedepends=('cargo' 'git')
# native-tls links OpenSSL; rust's unwinder links libgcc_s.
depends=('gcc-libs' 'openssl')
provides=('vibecoderstats')
conflicts=('vibecoderstats')
source=("git+${url}.git")
sha256sums=('SKIP')

pkgver() {
    cd "${srcdir}/${pkgname%-git}"
    # v1.2.3 -> 1.2.3; v1.2.3-5-gabcdef -> 1.2.3.r5.gabcdef. Before the
    # first tag, fall back to a revision count.
    local version
    version="$(
        git describe --long --tags 2>/dev/null |
            sed 's/^v//;s/\([^-]*-g\)/r\1/;s/-/./g'
    )"
    if [[ -z $version ]]; then
        version="0.1.0.r$(git rev-list --count HEAD).$(git rev-parse --short HEAD)"
    fi
    printf '%s' "$version"
}

build() {
    cd "${srcdir}/${pkgname%-git}"
    # Release build optimized for the building machine's CPU — AUR packages
    # build locally, so native is safe here. A defined RUSTFLAGS, even an
    # empty one, means the caller is in control; only an unset variable
    # gets our override. Same guard as scripts/build-release.sh.
    if [[ ! -v RUSTFLAGS ]]; then
        export RUSTFLAGS='-C target-cpu=native'
    fi
    cargo build --release --locked
}

package() {
    cd "${srcdir}/${pkgname%-git}"
    install -Dm755 target/release/vibecoderstats \
        "${pkgdir}/usr/bin/vibecoderstats"
    install -Dm644 LICENSE-MIT LICENSE-APACHE \
        -t "${pkgdir}/usr/share/licenses/${pkgname}/"
}
