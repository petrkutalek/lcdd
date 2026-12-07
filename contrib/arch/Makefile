# Arch Linux package of lcdd from the latest GitHub release; run in this directory as
# a regular user. makepkg runs in build/ on a copy of the PKGBUILD, because it writes
# the pkgver of that release back into the file; the git clone stays in build/lcdd.
#   make            build the package (makepkg, with check())
#   make install    build it and install it with pacman (sudo)
#   make srcinfo    write .SRCINFO from the PKGBUILD (for the AUR)
#   make lint       namcap on the PKGBUILD and the built package
#   make clean      remove build/ (clone, build directories, packages) and .SRCINFO
# Extra makepkg options: make MAKEPKG="makepkg --nodeps"

.POSIX:
.PHONY: all package install srcinfo lint clean stage

MAKEPKG = makepkg

all: package

stage:
	mkdir -p build
	cp PKGBUILD lcdd.install build/
	if [ -d keys ]; then cp -R keys build/; fi

package: stage
	cd build && $(MAKEPKG) -f

install: stage
	cd build && $(MAKEPKG) -f -si

srcinfo: .SRCINFO

.SRCINFO: PKGBUILD
	$(MAKEPKG) --printsrcinfo > $@.tmp && mv $@.tmp $@

lint:
	cd build && namcap -i PKGBUILD $$($(MAKEPKG) --packagelist)

clean:
	rm -rf build
	rm -f .SRCINFO .SRCINFO.tmp
