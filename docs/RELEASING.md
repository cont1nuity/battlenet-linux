# Releasing

A release is a git tag plus a GitHub release. Publishing the GitHub release starts
[`.github/workflows/release.yml`](../.github/workflows/release.yml), which builds the launcher, attaches the tarball, the
x86_64 AppImage and `SHA256SUMS`, and can update the AUR package.

## One-time setup

### GitHub

1. Create the repository and push `main` (see the README for the commands).
2. *Settings → Sponsors* is on your profile, not the repository: enable GitHub Sponsors at
   <https://github.com/sponsors/muleyo>. `.github/FUNDING.yml` then shows the Sponsor button.
3. *Settings → Actions → General → Workflow permissions*: "Read and write permissions" (the release job uploads files).
4. *Settings → Pages → Build and deployment → Source*: "GitHub Actions". The [pages workflow](../.github/workflows/pages.yml)
   then publishes `site/` (with the screenshots and the logo) to <https://muleyo.github.io/battlenet-linux/> whenever those
   files change on `main`. Put the address in the repository's "Website" field too.

### AUR

Not published yet: the AUR is closed for new registrations. Everything below is ready for when it opens, and the release
workflow skips the AUR step until `AUR_PUBLISH` is set.

1. Make an account on <https://aur.archlinux.org> and add your SSH public key to it (*My Account*).
2. Reserve the package name by pushing the first version by hand (the AUR creates the package on the first push):

   ```sh
   git clone ssh://aur@aur.archlinux.org/battlenet-linux.git aur-battlenet-linux
   cd aur-battlenet-linux
   cp ../battlenet-linux/packaging/aur/PKGBUILD .
   updpkgsums                              # needs the v0.1.0 release (or tag) to exist on GitHub
   makepkg --printsrcinfo > .SRCINFO
   git add PKGBUILD .SRCINFO
   git commit -m "Initial import: battlenet-linux 0.1.0"
   git push origin master
   ```

   The AUR uses the branch name `master`.
3. Optional, to update the AUR from the release workflow: create a key pair used for nothing else
   (`ssh-keygen -t ed25519 -f aur-key`), add `aur-key.pub` to your AUR account, add the private key as the repository
   secret `AUR_SSH_PRIVATE_KEY`, and set the repository variable `AUR_PUBLISH` to `true`
   (*Settings → Secrets and variables → Actions*).

`mingw-w64-gcc` is an AUR package itself, so an AUR helper installs it as a build dependency. It builds the small
Windows helper that writes the game login.

## A release

1. Add a section for the new version to `CHANGELOG.md` and push it to `main`. The version number itself is not edited
   anywhere: the workflow takes it from the tag.
2. Publish the release from the tag (this is what starts the workflow). With the GitHub CLI:

   ```sh
   gh release create v0.1.2 --target main --title "v0.1.2" --generate-notes
   ```

   or use *Releases → Draft a new release* in the browser. The notes you give are replaced by the changelog section.
3. The workflow sets the crate version, the binaries, the file names, the About page and the AUR `pkgver` from the tag
   (it has to look like `v1.2.3`), builds on Ubuntu 22.04 (so the binaries run on any distribution with glibc 2.35 or
   newer), copies the `CHANGELOG.md` section of that version into the release notes (and fails when there is none) and
   uploads the files. Check the *Actions* tab.

The version in `Cargo.toml` in the repository is only what local builds report. It does not have to be kept in step with
the releases, but updating it now and then keeps the About page of a development build honest.

## The AUR package without the workflow

After the GitHub release exists:

```sh
cd aur-battlenet-linux
cp ../battlenet-linux/packaging/aur/PKGBUILD .
sed -i -e 's/^pkgver=.*/pkgver=0.1.1/' -e 's/^pkgrel=.*/pkgrel=1/' PKGBUILD
updpkgsums
makepkg --printsrcinfo > .SRCINFO
extra-x86_64-build                          # from devtools: builds in a clean chroot; needs mingw-w64-gcc from the AUR
git add PKGBUILD .SRCINFO
git commit -m "Update to 0.1.1"
git push origin master
```

Changes to the packaging only (not the version) bump `pkgrel` instead.

## The AppImage locally

```sh
cargo build --release --locked --workspace
packaging/appimage/build.sh        # writes dist/battlenet-linux-<version>-x86_64.AppImage
```

It needs `curl`, `patchelf` and the GTK 3 / WebKitGTK 4.1 development packages, and should be built on the oldest
distribution it has to run on (the workflow uses Ubuntu 22.04).
