# shellcheck shell=bash
# Prepare a chroot environment for entering. Invoked with $packages filled with
# the list of packages that should be activated (via system/packages) and
# $recipeFile pointing to the recipe file. $networkEnabled is "true" or
# "false". $crossSysrootDir is set for cross-build repositories.

# ignore sigint but stop on every error
trap '' SIGINT
set -e

mkdir -p \
	dev \
	boot/system/packages \
	boot/system/cache/tmp \
	boot/system/packages \
	boot/system/settings/etc \
	boot/system/var/shared_memory

ln -sfn /boot/system system
ln -sfn /boot/system/bin bin
rm -rf packages
mkdir -p packages
ln -sfn /boot/system/cache/tmp tmp
ln -sfn /boot/system/settings/etc etc
ln -sfn /boot/system/var var

# activate system inputrc in chroot, for improved navigation
if [ -e /etc/inputrc ]; then
	cp /etc/inputrc boot/system/settings/etc/
fi
# setup basic profile
if ! [ -e boot/system/settings/etc/profile ]; then
	echo 'export PS1="\w> "' >boot/system/settings/etc/profile
	chmod +x boot/system/settings/etc/profile
fi
# copy network settings, if allowed
if $networkEnabled && ! [ -e boot/system/settings/network ]; then
	cp -r /system/settings/network boot/system/settings/
fi
# copy font settings, if any
if [ -d /system/settings/fonts ] && ! [ -e boot/system/settings/fonts ]; then
	cp -r /system/settings/fonts boot/system/settings/
fi

# remove any packages that may be lying around
rm -f boot/system/packages/*.hpkg

# link the list of required packages
for pkg in $packages; do
	ln -sfn "$pkg" boot/system/packages/
done

# silently unmount if needed, just to be on the safe side
if [ -e dev/console ]; then
	unmount dev
fi
if [ -e boot/system/bin ]; then
	unmount boot/system
fi

# if it has been defined, mount the cross-build sysroot
if [[ -n $crossSysrootDir ]]; then
	if [ -e $crossSysrootDir/boot/system/develop ]; then
		unmount $crossSysrootDir/boot/system
	fi
	mkdir -p $crossSysrootDir/boot/system/packages
	crossDevelPath=/boot/system/develop/cross
	ln -sfn \
		$crossDevelPath/haiku_cross_devel_sysroot_$targetArchitecture.hpkg \
		$crossSysrootDir/boot/system/packages/haiku_cross_devel_sysroot.hpkg
	mount -t packagefs -p "type system" $crossSysrootDir/boot/system
fi

# mount dev and system-packagefs
if $devFilterEnabled; then
	# Only expose the devices builds need. This requires a bindfs add-on
	# with include/exclude filtering support.
	mount -t bindfs -ro -p "source=/dev;include=$devInclude" dev
else
	mount -t bindfs -p "source /dev" dev
fi
mount -t packagefs -p "type system" boot/system
