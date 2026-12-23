# Für die Bauskripte: Version aus dem Kern. `here` ist der Ordner des Skripts.
version=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$here/../../Cargo.toml" | head -1)
# Eine wachsende Zahl daraus: 1.2.3 wird 10203.
build=$(echo "$version" | awk -F. '{ print $1 * 10000 + $2 * 100 + $3 }')
[ "$build" -gt 0 ] || { echo "Version nicht lesbar" >&2; exit 1; }
