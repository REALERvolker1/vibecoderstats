# Releasing

Steps for updating/releasing/maintaining the package on platforms.

Unless otherwise specified, all commands assume a clean, up-to-date git status.

## AUR

```bash
makepkg --printsrcinfo > .SRCINFO
git add PKGBUILD .SRCINFO
git commit -m "useful commit message"
git push
```

## Nix Flakes

N/A
