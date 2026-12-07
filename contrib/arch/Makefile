# Arch Linux package of lcdd; run in this directory as a regular user.
#   make            build the package (makepkg, with check())
#   make install    build it and install it with pacman (sudo)
#   make srcinfo    write .SRCINFO from the PKGBUILD (for the AUR)
#   make sums       update sha256sums in the PKGBUILD after a pkgver change
#   make lint       namcap on the PKGBUILD and the built package
#   make clean      remove the build directories, built packages and the downloaded
#                   source archive
#   make distclean  clean, and remove .SRCINFO
# Extra makepkg options: make MAKEPKG="makepkg --nodeps"

.POSIX:
.PHONY: all package install srcinfo sums lint clean distclean

MAKEPKG = makepkg

all: package

package:
	$(MAKEPKG) -f

install:
	$(MAKEPKG) -f -si

srcinfo: .SRCINFO

.SRCINFO: PKGBUILD
	$(MAKEPKG) --printsrcinfo > $@.tmp && mv $@.tmp $@

sums:
	updpkgsums

lint:
	namcap -i PKGBUILD $$($(MAKEPKG) --packagelist)

clean:
	rm -rf src pkg
	rm -f ./*.pkg.tar.* ./lcdd-*.tar.gz .SRCINFO.tmp

distclean: clean
	rm -f .SRCINFO
