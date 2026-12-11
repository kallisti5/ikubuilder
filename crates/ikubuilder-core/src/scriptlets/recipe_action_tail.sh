# shellcheck shell=bash
# Tail of the recipe action script.

# provide defaults for every action
PATCH()
{
	true
}

BUILD()
{
	true
}

INSTALL()
{
	true
}

TEST()
{
	true
}

updateRevisionVariables()
{
	true
}

# source the configuration file
. $fileToParse >/dev/null

# GCC 10+ defaults to -fno-common. Many older build systems rely on the
# historic tentative-definition behaviour (for example bash's termcap and
# readline globals). Provide a conservative default on native Haiku builds
# unless the recipe set its own flags. Debug-info packages keep -g.
if [ "${ikubuilderApplyCommonFlags:-}" = "1" ]; then
	if [ -z "${CFLAGS:-}" ]; then
		if [ -n "${DEBUG_INFO_PACKAGES:-}" ]; then
			export CFLAGS="-O2 -g -fcommon"
		else
			export CFLAGS="-O2 -fcommon"
		fi
	fi
	if [ -z "${CXXFLAGS:-}" ]; then
		if [ -n "${DEBUG_INFO_PACKAGES:-}" ]; then
			export CXXFLAGS="-O2 -g -fcommon"
		else
			export CXXFLAGS="-O2 -fcommon"
		fi
	fi
fi

# invoke the requested action
if [[ $quiet ]]; then
	$recipeAction >/dev/null
else
	$recipeAction
fi

# post-INSTALL work
if [ $recipeAction = "INSTALL" ]; then
	packageDebugInfos
fi
