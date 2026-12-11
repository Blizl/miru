SELINUX_DEVEL_MAKEFILE ?= /usr/share/selinux/devel/Makefile

.PHONY: all clean

all: miru.pp

miru.pp: miru.te miru.fc
	$(MAKE) -f $(SELINUX_DEVEL_MAKEFILE) miru.pp

clean:
	$(MAKE) -f $(SELINUX_DEVEL_MAKEFILE) clean
