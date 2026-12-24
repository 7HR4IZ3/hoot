#!/bin/sh
# Puts wgpu-native, which Blood draws with, in ~/.local/wgpu-native, with the compiler wrapper
# build.sh uses. Needs no root.
set -eu
version=v29.0.1.1
case "$(uname -sm)" in
    "Linux x86_64") file=wgpu-linux-x86_64-release.zip
        sum=95a4d90c071005a98d03eab348beaa6b07e16eb00d1dcdb9f8348f75eb97ec5a ;;
    *) echo "Only Linux on x86-64 is set up here." >&2; exit 1 ;;
esac
dir="$HOME/.local/wgpu-native"
if [ -e "$dir/lib/libwgpu_native.so" ]; then echo "wgpu-native is already in $dir"; else
    tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
    curl -fsSL -o "$tmp/$file" "https://github.com/gfx-rs/wgpu-native/releases/download/$version/$file"
    echo "$sum  $tmp/$file" | sha256sum -c - >/dev/null
    mkdir -p "$dir"
    python3 -I -c 'import sys, zipfile; zipfile.ZipFile(sys.argv[1]).extractall(sys.argv[2])' "$tmp/$file" "$dir"
    echo "wgpu-native $version is in $dir"
fi
cat > "$dir/wgpu-cc" <<'END'
#!/bin/sh
prefix="$HOME/.local/wgpu-native"
exec clang -DUI_LINUX_HAS_WGPU=1 -I"$prefix/include" -L"$prefix/lib" -Wl,-rpath,"$prefix/lib" "$@"
END
chmod +x "$dir/wgpu-cc"
