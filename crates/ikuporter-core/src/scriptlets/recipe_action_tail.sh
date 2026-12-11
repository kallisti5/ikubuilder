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
