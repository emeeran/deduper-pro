# Translations

Strings in the app that are wrapped in `tr("…")` are translatable.

1. Run `make pot` to refresh `po/deduper.pot`.
2. Start a language with `msginit -i po/deduper.pot -o po/<lang>.po -l <lang>` (for example `de`, `fr`, `pt_BR`) and add the code to `po/LINGUAS`.
3. Translate the `msgstr` lines. `make deb` compiles every `po/*.po` into the package.

Only part of the interface is wrapped so far (sidebar, menus, welcome tour); wrapping the rest is a good first contribution.
