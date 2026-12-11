# shellcheck shell=bash
# Tail of the config/recipe evaluator: source the file and print every
# supported attribute as KEY="value" (newlines escaped as \n).

updateRevisionVariables()
{
	local variable
	for variable in $revisionVariables; do
		eval "${variable}=\"${!variable}\""
	done
	unset revisionVariables
}

# source the configuration file
. $fileToParse >/dev/null

# select all environment vars we are interested in, which are all vars that
# match the given keys plus the ones that extend a given key by '_<something>'
supportedKeys=$(set | grep -E -o "^($supportedKeysPattern)(_[0-9a-zA-Z_]+)?=" \
	| cut -d= -f1)

# output the supported environment vars which have been set, quoting any
# newlines in their values
NL=$'\n'
for key in $supportedKeys
do
	if [[ -n ${!key+dummy} ]]
	then
		value=${!key}
		echo "$key=${value//$NL/\\n}"
	fi
done

for phase in ${recipePhases}; do
	if [ -n "$(type -t $phase)" ]; then
		echo "${phase}_DEFINED=1"
	fi
done
