#!/bin/sh
# Prints the newest listings on tori.fi. Run it with: via run tori/search "lasten sänky"
set -eu
on=${VIA_ON:-web}
via "$on" open "https://www.tori.fi/recommerce/forsale/search?sort=PUBLISHED_DESC&q=$(printf %s "$1" | sed 's/ /%20/g')"
via "$on" rows
