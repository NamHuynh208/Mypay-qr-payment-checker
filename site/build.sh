#!/usr/bin/env bash
# Builds the documentation site from docs/ into site/out: /vi/ (the default) and /en/.
# Needs mdBook: cargo install mdbook
set -euo pipefail
cd "$(dirname "$0")"
repo='https://github.com/NamHuynh208/Mypay-qr-payment-checker/blob/main'

rm -rf src out theme
mkdir src out theme
cp ../docs/logo.svg theme/favicon.svg
cp -R ../docs src/en
mv src/en/vi src/vi
mv src/en/images out/images

# Files outside docs/ are only on GitHub. Both languages share one images folder.
sed -i "s#](\.\./\.\./#]($repo/#g" src/vi/*.md
sed -i -e "s#](\.\./#]($repo/#g" -e 's#](images/#](../images/#g' src/en/*.md

for language in vi en; do
  MDBOOK_BOOK__LANGUAGE=$language MDBOOK_BOOK__SRC=src/$language \
    mdbook build . --dest-dir "$PWD/out/$language"
done
echo '<!doctype html><meta charset="utf-8"><title>Mypay</title><meta http-equiv="refresh" content="0; url=vi/index.html"><a href="vi/index.html">Tiếng Việt</a> | <a href="en/index.html">English</a>' > out/index.html
