# shellcheck shell=bash
# Clean up a chroot environment after it has been exited. Invoked with
# $buildOk indicating whether the build succeeded.

checkedUnmount()
{
	local mountPoint="$1"

	if ! [[ $mountPoint = /* ]]; then
		mountPoint=$PWD/$mountPoint
	fi

	local x=0
	while true; do
		if unmount "$mountPoint"; then
			break
		fi

		let x+=1
		if [ $x -ge 5 ]; then
			echo -e "Unable to unmount $mountPoint.\nFDs in use by applications:"
			fdinfo -d "$mountPoint"
			# Not running interactively: force an unmount.
			echo "Forcing unmount"
			unmount -f "$mountPoint"
			exit 1
		fi

		echo "unmounting $mountPoint failed - wait and retry ..."
		sleep $x
	done
}

trap '' SIGINT

# try to make sure we really are in a work directory
if ! echo $(basename $PWD) | grep -qE '^work-'; then
	echo "cleanupChroot invoked in $PWD, which doesn't seem to be a work dir!"
	exit 1
fi

# if it is defined, unmount the cross-build sysroot
if [[ -n $crossSysrootDir && -e $crossSysrootDir/boot/system/develop ]]; then
	checkedUnmount $crossSysrootDir/boot/system
fi

checkedUnmount dev
checkedUnmount boot/system

# wipe files and directories if it is ok to do so
if [[ $buildOk ]]; then
	echo "cleaning chroot folder"
	# Keep `packaging` for the staged package creation that happens after
	# the chroot exits; ikubuilder removes it once packages are created.
	rm -rf \
		boot \
		build-packages \
		dev \
		dummy-prefix \
		packages \
		repository
	rm -f \
		.PackageInfo \
		bin \
		etc \
		port.recipe \
		system \
		tmp \
		var
else
	echo "cleaning 'chroot/boot' folder"
	rm -rf boot
	echo "keeping chroot folder $PWD intact for inspection"
fi
