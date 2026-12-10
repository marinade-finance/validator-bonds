#!/bin/bash

args=(-L -H "Accept: application/vnd.github+json" -H "X-GitHub-Api-Version: 2022-11-28")

if [[ -n $GH_BEARER_TOKEN ]]; then
    args+=(-H "Authorization: Bearer $GH_BEARER_TOKEN")
fi

exec curl "${args[@]}" -- "$1"
