# Translations

`rgview.pot` lists every text RGView shows (NFR-I18N-01). The texts live in the `.slint` files
under `crates/rgview-app/ui`; messages built in Rust are in `ui/strings.slint`. The source
language is Australian English.

Regenerate the catalogue after changing any text:

```
slint-tr-extractor -o translations/rgview.pot --package-name RGView --package-version 0.1.0 crates/rgview-app/ui/*.slint
```

(`cargo install slint-tr-extractor --version 1.19.1`, matching the Slint version.)

A translation is a `.po` file made from `rgview.pot`, for example `translations/de/LC_MESSAGES/rgview.po`.
