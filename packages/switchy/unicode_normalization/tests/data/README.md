# Vendored Unicode data

| File | Source | License |
| --- | --- | --- |
| `NormalizationTest.txt.gz` | `https://www.unicode.org/Public/UCD/latest/ucd/NormalizationTest.txt` (18.0.0) | Unicode (`LICENSE-UNICODE.txt`) |
| `DerivedNormalizationProps.txt.gz` | `https://www.unicode.org/Public/UCD/latest/ucd/DerivedNormalizationProps.txt` (18.0.0) | Unicode |
| `CaseFolding.txt.gz` | `https://www.unicode.org/Public/UCD/latest/ucd/CaseFolding.txt` (18.0.0) | Unicode |

Fetched 2026-12-20. Each file is stored without its comments (except the first line, which
names the version) and gzip-compressed; the tests read them through `switchy_deflate`. To
refresh, download the same files and run, for each:

```sh
sed -E '1!{s/[[:space:]]*#.*//;/^$/d}' NormalizationTest.txt | gzip -9n > NormalizationTest.txt.gz
```

Keep them at the Unicode version of `src/tables.rs` (the tests check this).
