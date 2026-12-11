# shellcheck shell=bash
# Common shell helpers available to every recipe action.
# This file is intentionally kept as plain shell so recipes remain ordinary
# bash scripts, exactly like they are in HaikuPorts.

set -e

getPackagePrefix()
{
	# Usage: getPackagePrefix <packageSuffix>
	local packageSuffix="$1"
	local packageLinksDir="$(dirname $installDestDir$portPackageLinksDir)"
	eval "local packageName=\"\$PACKAGE_NAME_$packageSuffix\""
	if [ -z "$packageName" ]; then
		eval "local packageArchitectures=\"\$ARCHITECTURES_$packageSuffix\""
		if [[ "$packageArchitectures" == *any* ]]; then
			local packageName="${portBaseName}_$packageSuffix"
		else
			local packageName="${portName}_$packageSuffix"
		fi
	fi
	eval "local packageVersion=\"\$PACKAGE_VERSION_$packageSuffix\""
	if [ -z "$packageVersion" ]; then
		local packageVersion="$portVersion"
	fi
	local linksDir="$packageLinksDir/$packageName-$packageVersion-$REVISION"
	local packagePrefix="$linksDir/.self"

	echo $packagePrefix
}

defineDebugInfoPackage()
{
	# Usage: defineDebugInfoPackage [ --directory <toDirectory> ]
	#	<basePackageName> <path> ...
	if [ $# -lt 2 -o "$1" = "--directory" -a $# -lt 4 ]; then
		echo >&2 "Usage: defineDebugInfoPackage [ --directory <toDirectory> ]"
			"<packageSuffix> <path> ..."
		exit 1
	fi

	local destDir=$debugInfoDir
	local debugInfoSuffix="($portRevisionedName)"
	if [ "$1" = "--directory" ]; then
		destDir="$2"
		shift 2
	fi

	local basePackageName=$1
	shift 1

	local packageName=${basePackageName}_debuginfo
	local packageSuffix=debuginfo

	local provides=PROVIDES_$packageSuffix
	local requires=REQUIRES_$packageSuffix
	printf -v $provides "%s" "${packageName} = $portVersion"
	printf -v $requires "%s" "${basePackageName} == $portVersion base"

	local paths=DEBUG_INFO_PATHS_$packageSuffix
	local debugInfos=DEBUG_INFO_DEBUG_INFOS_$packageSuffix

	DEBUG_INFO_PACKAGES="$DEBUG_INFO_PACKAGES $packageSuffix"

	while [ $# -ge 1 ]; do
		local path=$1
		shift

		local entityName=$(basename $path)
		local providesEntity="debuginfo:${entityName//-/_}($basePackageName)"
		printf -v $provides "%s\n%s" "${!provides}" \
			"\"$providesEntity\" = $portVersion"

		local debugInfo="$destDir/$(basename $path)$debugInfoSuffix.debuginfo"
		eval "local count=\${#$paths[*]}"
		eval "$paths[$count]=\"$path\""
		eval "$debugInfos[$count]=\"$debugInfo\""
	done
}

getTargetArchitectureCommand()
{
	# Usage: getTargetArchitectureCommand <command>
	if [ $# -lt 1 ]; then
		echo >&2 "Usage: getTargetArchitectureCommand <command>"
		exit 1
	fi

	local command=$1

	if [[ $isCrossRepository == true && $portName != *_cross_* ]]; then
		echo ${effectiveTargetMachineTriple}-$command
	else
		echo $command
	fi
}

runConfigure()
{
	# helper function to invoke a configure script with the correct directory
	# arguments
	varsToOmit=""
	omitBuildSpec=false

	while [ $# -ge 1 ]; do
		case $1 in
			--omit-dirs)
				shift 1
				if [ $# -lt 1 ]; then
					echo "runConfigure: \"--omit-dirs\" needs an argument!" >&2
				fi
				varsToOmit="$1"
				shift 1
				;;
			--omit-buildspec)
				omitBuildSpec=true
				shift 1
				;;
			*)
				break
				;;
		esac
	done

	if [ $# -lt 1 ]; then
		echo "Usage: runConfigure [ --omit-dirs <dirsToOmit> ]" \
			"[ --omit-buildspec ] <configure> <argsToConfigure> ..." >&2
		exit 1
	fi

	if [ -n "$CFLAGS" ]; then
		if [[ $CFLAGS != *"-O"* ]]; then
			echo "runConfigure: Must specify optimization flags when overriding CFLAGS."
			echo "	(autotools configure will not use the default ones in that case.)"
			exit 1
		elif [[ $CFLAGS != *-g* ]] && [ -n "$DEBUG_INFO_PACKAGES" ]; then
			echo "runConfigure: overriding CFLAGS without -g with debug info packages specified"
			echo "note: you probably want to add -g to CFLAGS"
			exit 1
		elif [[ $CFLAGS = *-g* ]] && [ -z "$DEBUG_INFO_PACKAGES" ]; then
			echo "runConfigure: overriding CFLAGS with -g without debug info packages specified"
			echo "note: you probably want to remove -g from CFLAGS"
			exit 1
		fi
	fi
	if [ -n "$CXXFLAGS" ]; then
		if [[ $CXXFLAGS != *"-O"* ]]; then
			echo "runConfigure: Must specify optimization flags when overriding CXXFLAGS."
			echo "	(autotools configure will not use the default ones in that case.)"
			exit 1
		elif [[ $CXXFLAGS != *-g* ]] && [ -n "$DEBUG_INFO_PACKAGES" ]; then
			echo "runConfigure: overriding CXXFLAGS without -g with debug info packages specified"
			echo "note: you probably want to add -g to CXXFLAGS"
			exit 1
		elif [[ $CXXFLAGS = *-g* ]] && [ -z "$DEBUG_INFO_PACKAGES" ]; then
			echo "runConfigure: overriding CXXFLAGS with -g without debug info packages specified"
			echo "note: you probably want to remove -g from CXXFLAGS"
			exit 1
		fi
	fi

	configure=$1
	shift 1

	# build the directory arguments string
	dirArgs=""
	for dir in $configureDirVariables; do
		if ! [[ "$varsToOmit" =~ (^|\ )${dir}($|\ ) ]]; then
			dirArgs="$dirArgs --${dir,,}=${!dir}"
		fi
	done

	# explicitly set build target for native build (avoid guessing)
	buildSpec=""
	if [[ $omitBuildSpec != true && $isCrossRepository != true ]]; then
		buildSpec="--build=$effectiveTargetMachineTriple"
	fi

	$configure $dirArgs $buildSpec $@
}

cmake()
{
	if [[ "$*" != *--install* ]] && [[ "$*" != *--build* ]]; then
		if [[ "$*" != *CMAKE_BUILD_TYPE* ]]; then
			echo "error: invoking cmake without CMAKE_BUILD_TYPE specified!"
			echo "note: you probably want -DCMAKE_BUILD_TYPE=Release or -DCMAKE_BUILD_TYPE=RelWithDebInfo"
			exit 1
		elif [[ "$*" = *CMAKE_BUILD_TYPE=Release* ]] && [ -n "$DEBUG_INFO_PACKAGES" ]; then
			echo "error: invoking cmake with -DCMAKE_BUILD_TYPE=Release with debug info packages specified"
			echo "note: you probably want -DCMAKE_BUILD_TYPE=RelWithDebInfo"
			exit 1
		elif [[ "$*" = *CMAKE_BUILD_TYPE=RelWithDebInfo* ]] && [ -z "$DEBUG_INFO_PACKAGES" ]; then
			echo -n "error: invoking cmake with -DCMAKE_BUILD_TYPE=RelWithDebInfo without debug info "
			echo "packages specified"
			echo "note: you probably want -DCMAKE_BUILD_TYPE=Release"
			exit 1
		fi
	fi

	CMAKE=$portPackageLinksDir/cmd~cmake/bin/cmake
	if [ ! -f $CMAKE ]; then
		CMAKE=$(type -Pp cmake)
	fi

	$CMAKE "$@"
}

meson()
{
	if [[ "$*" != *buildtype* ]] && [[ "$*" != compile* ]] \
			&& [[ "$*" != install* ]] && [[ "$*" != test* ]]; then
		echo "error: invoking meson without --buildtype argument"
		echo "note: you probably want --buildtype=release or --buildtype=debugoptimized"
		exit 1
	elif [[ "$*" = *buildtype=release* ]] && [ -n "$DEBUG_INFO_PACKAGES" ]; then
		echo "error: invoking meson with --buildtype=release with debug info packages specified"
		echo "note: you probably want --buildtype=debugoptimized"
		exit 1
	elif [[ "$*" = *buildtype=debugoptimized* ]] && [ -z "$DEBUG_INFO_PACKAGES" ]; then
		echo "error: invoking meson with --buildtype=debugoptimized without debug info packages specified"
		echo "note: you probably want --buildtype=release"
		exit 1
	fi

	MESON=$portPackageLinksDir/cmd~meson/bin/meson
	if [ ! -f $MESON ]; then
		MESON=$(type -Pp meson)
	fi

	if [[ "$*" != compile* ]] && [[ "$*" != install* ]] \
		&& [[ "$*" != test* ]]; then
		local PATTERN='^setup (.*)'
		if [[ "$*" =~ $PATTERN ]]; then
			$MESON setup --wrap-mode=nodownload ${BASH_REMATCH[1]}
		else
			$MESON --wrap-mode=nodownload "$@"
		fi
	else
		$MESON "$@"
	fi
}

fixDevelopLibDirReferences()
{
	# Usage: fixDevelopLibDirReferences <file> ...
	for file in $*; do
		sed -i "s,$libDir,$developLibDir,g" $file
		# Artifacts from an earlier build (or a build before the sandbox
		# prefix rewrite) may still reference the staging links directory.
		if [ -n "$ikubuilderStagePrefix" ]; then
			sed -i "s,$ikubuilderStagePrefix/lib,$developLibDir,g" $file
		fi
	done
}

prepareInstalledDevelLib()
{
	if [ $# -lt 1 ]; then
		echo >&2 "Usage: prepareInstalledDevelLib <libBaseName>" \
			"[ <soPattern> [ <pattern> ] ]"
		exit 1
	fi

	mkdir -p $installDestDir$developLibDir

	local libBaseName=$1
	local soPattern=$2
	local pattern=$3

	local sharedLib=""
	local sonameLib=""
	local soname=""
	local readelf=$(getTargetArchitectureCommand readelf)
	local hasReadelf=0

	if ! command -v sed >/dev/null 2>&1; then
		echo >&2 "prepareInstalledDevelLib needs sed in BUILD_PREREQUIRES"
		exit 1
	fi

	command -v $readelf >/dev/null 2>&1 && hasReadelf=1

	for lib in $installDestDir$libDir/${libBaseName}${soPattern:-.so*}; do
		if [ -f $lib -a ! -h $lib ]; then
			if [ "$hasReadelf" != 1 ]; then
				echo >&2 "prepareInstalledDevelLib needs $readelf in BUILD_PREREQUIRES"
				exit 1
			fi

			sharedLib=$lib
			set +e
			sonameLine=$($readelf --dynamic $lib | grep SONAME)
			set -e
			if [ -n "$sonameLine" ]; then
				soname=$(echo "$sonameLine" | sed 's,.*\[\(.*\)\].*,\1,')
				if [ "$soname" != "$sonameLine" ]; then
					sonameLib=$installDestDir$libDir/$soname
				else
					soname=""
				fi
			fi

			break;
		fi
	done

	if [ -f "$installDestDir$libDir/$libBaseName.so" ] \
			&& [ -f "$installDestDir$libDir/$libBaseName.a" \
				-o -f "$installDestDir$developLibDir/$libBaseName.a" ]; then
		echo "prepareInstalledDevelLib error:" \
			"there is both a shared and a static library for $libBaseName!"
		exit 1
	fi

	for lib in $installDestDir$libDir/${libBaseName}${pattern:-.*}; do
		if [ "$lib" = "$sharedLib" ]; then
			symlinkRelative -s $installDestDir$libDir/$(basename $lib) \
				$installDestDir$developLibDir/
		elif [ "$lib" = "$sonameLib" ]; then
			ln -s $(basename $sharedLib) $installDestDir$developLibDir/$soname
		else
			if [[ "$lib" = *.la ]]; then
				fixDevelopLibDirReferences $lib
			fi
			mv $lib $installDestDir$developLibDir/
		fi
	done
}

prepareInstalledDevelLibs()
{
	while [ $# -ge 1 ]; do
		prepareInstalledDevelLib $1
		shift 1
	done
}

fixPkgconfig()
{
	sourcePkgconfigDir=$installDestDir$libDir/pkgconfig
	targetPkgconfigDir=$installDestDir$developLibDir/pkgconfig

	if [ ! -d $sourcePkgconfigDir ]; then
		return
	fi

	mkdir -p $targetPkgconfigDir

	for file in $sourcePkgconfigDir/*; do
		name=$(basename $file)
		if [ "$1" == "strict" ] ; then
			sed -e 's,^libdir=${prefix}/'${relativeLibDir}',libdir=${prefix}/'${relativeDevelopLibDir}',' \
				$file > $targetPkgconfigDir/$name
		else
			sed -e 's,^libdir=\(.*\),libdir=${prefix}/'${relativeDevelopLibDir}',' \
				-e 's,^includedir=\(.*\),includedir=${prefix}/'${relativeIncludeDir}',' \
				$file > $targetPkgconfigDir/$name
		fi
		if [ -n "$ikubuilderStagePrefix" ]; then
			sed -i "s,$ikubuilderStagePrefix,$prefix,g" \
				$targetPkgconfigDir/$name
		fi
	done

	rm -r $sourcePkgconfigDir
}

fixCMake()
{
	sourceCMakeDir=$installDestDir$libDir/cmake
	targetCMakeDir=$installDestDir$developLibDir/cmake

	if [ ! -d $sourceCMakeDir ]; then
		return
	fi

	mkdir -p $targetCMakeDir

	for path in $(find $sourceCMakeDir); do
		name=$(realpath --relative-to="$sourceCMakeDir" $path)
		if [ -d $path ]; then
			mkdir -p $targetCMakeDir/$name
			continue
		fi

		sed -e "s,${libDir},${developLibDir}," \
			$path > $targetCMakeDir/$name
		if [ -n "$ikubuilderStagePrefix" ]; then
			sed -i "s,$ikubuilderStagePrefix,$prefix,g" \
				$targetCMakeDir/$name
		fi
	done

	rm -r $sourceCMakeDir
}

fixLibtoolArchives()
{
	if [ ! -d $installDestDir$developLibDir ]; then
		return
	fi

	for laFile in $installDestDir$developLibDir/*.la; do
		for laPath in `sed "s/ /\n/g;s/'$//;" < $laFile | sed -n '/\/packages\/.*\.la/p;'`; do
			lib="`echo "$laPath" | sed 's,.*/,,;s/\.la//'`"
			for dep in "lib~$lib$secondaryArchSuffix" "lib~`echo "$lib" | tr '[A-Z]' '[a-z]'`$secondaryArchSuffix" "lib~${lib%%[0-9]*}$secondaryArchSuffix"; do
				test -h "/packages/$portRevisionedName/$dep" && break
			done
			if test ! -h "/packages/$portRevisionedName/$dep"; then
				echo >&2 "fixLibtoolArchives unable to find lib~ symlink for '$lib'"
				continue
			fi
			fixedLaPath="`echo "$laPath" | sed "s|/packages/[^/]*/[^/]*/|/packages/$portRevisionedName/$dep/|"`"
			sed -i "s|${laPath%/*}\>|${fixedLaPath%/*}|g" "$laFile"
		done
	done
}

addResourcesToBinaries()
{
	# Usage: addResourcesToBinaries <rdefPath> <path> ...
	if [ $# -lt 2 ]; then
		echo >&2 "Usage: addResourcesToBinaries <rdefPath> <path> ..."
		exit 1
	fi

	local rdefPath="$1"
	shift 1

	local rsrcPath="/tmp/tmp_resources_$$.rsrc"
	rm -f "$rsrcPath"
	rc -o "$rsrcPath" "$rdefPath"

	while [ $# -gt 0 ]; do
		local path="$1"
		shift 1

		xres -o "$path" "$rsrcPath"
	done
	rm -f "$rsrcPath"
}

symlinkRelative()
{
	local flags
	while [ $# -ge 1 ] && [[ "$1" = -* ]]; do
		flags="$flags $1"
		shift 1
	done

	if [ $# -lt 2 ]; then
		echo "Usage: symlinkRelative <flags> <from> ... <to>" >&2
		exit 1
	fi

	declare -a fromPaths
	while [ $# -gt 1 ]; do
		fromPaths[${#fromPaths[@]}]="$1"
		shift 1
	done
	local toPath="$1"

	if [[ "$toPath" != /* ]]; then
		toPath="$(pwd)/$toPath"
	fi

	declare -a toPathPrefixes
	declare -a toPathUpPrefixes
	local path="$toPath"
	if [ -d "$path" ]; then
		path="$path/_"
	fi
	local upPrefix=
	while [ "$path" != / ]; do
		path="$(dirname "$path")"
		toPathPrefixes=("$path" "${toPathPrefixes[@]}")
		toPathUpPrefixes=("$upPrefix" "${toPathUpPrefixes[@]}")
		upPrefix=${upPrefix}../
	done

	declare -a processedFromPaths
	local fromPath
	for fromPath in "${fromPaths[@]}"; do
		if [[ "$fromPath" != /* ]]; then
			fromPath="$(pwd)/$fromPath"
		fi

		declare -a fromPathPrefixes
		local path="$fromPath"
		while [ "$path" != / ]; do
			path="$(dirname "$path")"
			fromPathPrefixes=("$path" "${fromPathPrefixes[@]}")
		done

		local commonPrefix
		local i
		for (( i=0 ; i<${#fromPathPrefixes[@]} ; i++ )) ; do
			if [ "${fromPathPrefixes[$i]}" != "${toPathPrefixes[$i]}" ]; then
				break
			fi
			commonPrefix="${fromPathPrefixes[$i]}"
			upPrefix="${toPathUpPrefixes[$i]}"
		done
		local prefixLength=${#commonPrefix}
		if [ $prefixLength -gt 1 ]; then
			prefixLength=$[$prefixLength + 1]
		fi
		local fromSuffix="${fromPath:$prefixLength}"
		local toSuffix="${toPath:$prefixLength}"

		processedFromPaths[${#processedFromPaths[@]}]="$upPrefix$fromSuffix"
	done

	ln $flags "${processedFromPaths[@]}" "$toPath"
}

addAppDeskbarSymlink()
{
	if [ $# -lt 1 ]; then
		echo >&2 "Usage: addAppDeskbarSymlink <appPath> [ <entryName> ]"
		exit 1
	fi

	appPath="$1"
	shift 1
	if [ $# -lt 1 ]; then
		entryName="$(basename "$appPath")"
	else
		entryName=$1
	fi

	targetDir=$dataDir/deskbar/menu/Applications
	mkdir -p $targetDir
	symlinkRelative -s "$appPath" "$targetDir/$entryName"
}

addAppletDeskbarSymlink()
{
	if [ $# -lt 1 ]; then
		echo >&2 "Usage: addAppletDeskbarSymlink <appPath> [ <entryName> ]"
		exit 1
	fi

	appPath="$1"
	shift 1
	if [ $# -lt 1 ]; then
		entryName="$(basename "$appPath")"
	else
		entryName=$1
	fi

	targetDir="$dataDir/deskbar/menu/Desktop applets"
	mkdir -p "$targetDir"
	symlinkRelative -s "$appPath" "$targetDir/$entryName"
}

addPreferencesDeskbarSymlink()
{
	if [ $# -lt 1 ]; then
		echo >&2 "Usage: addPreferencesDeskbarSymlink <appPath> [ <entryName> ]"
		exit 1
	fi

	appPath="$1"
	shift 1
	if [ $# -lt 1 ]; then
		entryName="$(basename "$appPath")"
	else
		entryName=$1
	fi

	targetDir=$dataDir/deskbar/menu/Preferences
	mkdir -p $targetDir
	symlinkRelative -s "$appPath" "$targetDir/$entryName"
}

packageEntries()
{
	# Usage: packageEntries <packageSuffix> <entry> ...
	if [ $# -lt 2 ]; then
		echo >&2 "Usage: packageEntries <packageSuffix> <entry> ..."
		exit 1
	fi

	local packageSuffix="$1"
	shift 1

	local packagePrefix=$(getPackagePrefix $packageSuffix)

	echo $packagePrefix

	for file; do
		if [[ "$file" = /* ]]; then
			if [[ "$file" =~ "$installDestDir$prefix"/(.*) ]]; then
				file=${BASH_REMATCH[1]}
			else
				echo >&2 "packageEntries: error: absolute entry \"$file\""
				echo >&2 "doesn't appear to be in \"$installDestDir$prefix\"."
			fi
		fi

		targetFile="$packagePrefix/$file"
		targetDir="${targetFile%/*}"
		[[ -d "$targetDir" ]] || mkdir -p "$targetDir"
		mv "$installDestDir$prefix/$file" "$targetDir"
	done
}

extractDebugInfo()
{
	# Usage: extractDebugInfo <path> <debugInfoPath>
	if [ $# -ne 2 ]; then
		echo >&2 "Usage: extractDebugInfo <path> <debugInfoPath>"
		exit 1
	fi

	local path="$1"
	local debugInfoPath="$2"

	mkdir -p "$(dirname $debugInfoPath)"

	local objcopy=$(getTargetArchitectureCommand objcopy)
	local strip=$(getTargetArchitectureCommand strip)
	local tmpfile=$(mktemp)

	$objcopy --only-keep-debug "$path" "$debugInfoPath"
	xres -o $tmpfile "$path"
	$strip --strip-debug "$path"
	$objcopy --add-gnu-debuglink="$debugInfoPath" "$path"

	if [ -e $tmpfile ]; then
		xres -o "$path" $tmpfile
		rm $tmpfile
	fi
}

packageDebugInfos()
{
	local packageSuffix
	for packageSuffix in $DEBUG_INFO_PACKAGES; do
		local paths=DEBUG_INFO_PATHS_$packageSuffix
		local debugInfos=DEBUG_INFO_DEBUG_INFOS_$packageSuffix

		eval "local count=\${#$paths[*]}"
		local i
		for i in $(seq 0 $[$count - 1]); do
			eval "local path=\${$paths[$i]}"
			eval "local debugInfo=\${$debugInfos[$i]}"
			extractDebugInfo "$path" "$debugInfo"
			packageEntries $packageSuffix "$debugInfo"

			local directory=$(dirname "$debugInfo")
			rmdir $directory 2> /dev/null || true
		done
	done
}
