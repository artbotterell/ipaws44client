#!/bin/sh
# make-app.sh BINARY OUTDIR: build OUTDIR/ipawsClient.app, which opens the
# watcher window (ipawsClient gui). Used by the release workflow; unsigned.
set -eu
bin=$1 out=$2
here=$(dirname "$0")
version=$(sed -n 's/^version = "\(.*\)"/\1/p' "$here/../Cargo.toml" | head -1)
app="$out/ipawsClient.app/Contents"
mkdir -p "$app/MacOS"
cp "$bin" "$app/MacOS/ipawsClient"
printf '#!/bin/sh\nexec "$(dirname "$0")/ipawsClient" gui\n' > "$app/MacOS/launch"
chmod +x "$app/MacOS/launch" "$app/MacOS/ipawsClient"
sed "s/VERSION/$version/" "$here/Info.plist" > "$app/Info.plist"
