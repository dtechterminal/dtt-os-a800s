################################################################################
#
# dtt-bins: prebuilt DTT OS Rust binaries (static armv7-unknown-linux-musleabihf)
#
################################################################################

DTT_BINS_VERSION = local
# The directory comes from DTT_PREBUILT_DIR (not DTT_BINS_DIR: Buildroot
# defines DTT_BINS_DIR itself, as this package's build directory).
DTT_BINS_SITE = $(call qstrip,$(BR2_PACKAGE_DTT_BINS_DIR))
ifeq ($(BR2_PACKAGE_DTT_BINS)$(DTT_BINS_SITE),y)
$(error dtt-bins: set DTT_PREBUILT_DIR or BR2_PACKAGE_DTT_BINS_DIR)
endif
DTT_BINS_SITE_METHOD = local
# Our code is MIT OR Apache-2.0 (LICENSE-MIT, LICENSE-APACHE; os/build.sh copies them here).
DTT_BINS_LICENSE = MIT or Apache-2.0
DTT_BINS_LICENSE_FILES = LICENSE-MIT LICENSE-APACHE
DTT_BINS_INSTALL_STAGING = NO

# One multi-call binary, /usr/bin/dtt (dtt/, built by os/build.sh), and a link per applet
# under the path the separate binary had, so services.toml, scripts and pidof see the same
# names. Must match dtt/src/main.rs APPLETS (a test there checks this line).
# shell carries powerd and stockbridge (`shell powerd`, `shell stockbridge`).
DTT_BINS_APPLETS = camweb cardv-wrapper dtt-supervisor dtt-updater netd perfd shell speedcamd

define DTT_BINS_INSTALL_TARGET_CMDS
	if [ -f $(@D)/dtt ]; then \
		$(INSTALL) -D -m 0755 $(@D)/dtt $(TARGET_DIR)/usr/bin/dtt || exit 1; \
		$(foreach a,$(DTT_BINS_APPLETS),rm -f $(TARGET_DIR)/usr/bin/$(a); ln -s dtt $(TARGET_DIR)/usr/bin/$(a) || exit 1;) \
	elif [ "$(BR2_PACKAGE_DTT_BINS_REQUIRE_ALL)" = "y" ]; then \
		echo "dtt-bins: missing dtt in $(DTT_BINS_SITE)"; exit 1; \
	else \
		echo "dtt-bins: WARNING: dtt missing, image is not releasable"; \
	fi
	# recorderd: its own binary (dynamic glibc 2.30 for the SigmaStar libraries, recorderd/build.sh),
	# run only when the recorder switch selects it (os/README.md "Recorder switch").
	if [ -f $(@D)/recorderd ]; then \
		$(INSTALL) -D -m 0755 $(@D)/recorderd $(TARGET_DIR)/usr/bin/recorderd || exit 1; \
	elif [ "$(BR2_PACKAGE_DTT_BINS_REQUIRE_ALL)" = "y" ]; then \
		echo "dtt-bins: missing recorderd in $(DTT_BINS_SITE)"; exit 1; \
	else \
		rm -f $(TARGET_DIR)/usr/bin/recorderd; \
		echo "dtt-bins: WARNING: recorderd missing, the recorder switch keeps cardv"; \
	fi
endef

$(eval $(generic-package))
