# Plugin data

Tab-separated tables compiled into the program. Windows reads their pages from the program file
when a plugin first searches them.

| File | Contents | Source |
| :--- | :--- | :--- |
| `emoji.tsv` | Emoji, name, keywords; common ones first | Unicode emoji-test 16.0 and CLDR annotations, [Unicode License v3](https://www.unicode.org/license.txt) |
| `words.txt` | 2048 words for passphrases | [BIP-39 English list](https://github.com/bitcoin/bips/blob/master/bip-0039/english.txt), MIT |
| `countries.tsv` | Names, ISO codes, calling codes, currencies, capitals | [datasets/country-codes](https://github.com/datasets/country-codes), public domain (PDDL) |
| `elements.tsv` | Periodic table | [PubChem](https://pubchem.ncbi.nlm.nih.gov/periodic-table/), public domain |
| `mime.tsv` | Content type of common file extensions | [mime-db](https://github.com/jshttp/mime-db), MIT |
| `colors.tsv` | CSS color names | CSS Color Module Level 4 |
| `zones.tsv` | Cities and their Windows time zone | Written for Wincast |
| `http.tsv`, `ports.tsv`, `shortcuts.tsv`, `symbols.tsv`, `kaomoji.tsv`, `pages.tsv` | Reference lists | Written for Wincast |
