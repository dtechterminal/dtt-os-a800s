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
# The repository has no LICENSE file yet (open question for the owner).
DTT_BINS_LICENSE = PROPRIETARY
DTT_BINS_INSTALL_STAGING = NO

# Binary name, destination, mode. netd does not exist yet (owned by another
# component); it is installed when present.
# shell also carries powerd and stockbridge (`shell powerd`, `shell stockbridge`).
DTT_BINS_REQUIRED = dtt-supervisor cardv-wrapper dtt-updater camweb shell
DTT_BINS_OPTIONAL = netd

define DTT_BINS_INSTALL_TARGET_CMDS
	$(foreach b,$(DTT_BINS_REQUIRED), \
		if [ -f $(@D)/$(b) ]; then \
			$(INSTALL) -D -m 0755 $(@D)/$(b) $(TARGET_DIR)/usr/bin/$(b) || exit 1; \
		elif [ "$(BR2_PACKAGE_DTT_BINS_REQUIRE_ALL)" = "y" ]; then \
			echo "dtt-bins: missing $(b) in $(DTT_BINS_SITE)"; exit 1; \
		else \
			echo "dtt-bins: WARNING: $(b) missing, image is not releasable"; \
		fi;)
	$(foreach b,$(DTT_BINS_OPTIONAL), \
		if [ -f $(@D)/$(b) ]; then \
			$(INSTALL) -D -m 0755 $(@D)/$(b) $(TARGET_DIR)/usr/bin/$(b) || exit 1; \
		fi;)
endef

$(eval $(generic-package))
