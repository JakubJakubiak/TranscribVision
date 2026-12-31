Kod z https://github.com/dkaraush/tinyasr, commit c2e03f26442ab2e4b9e14c3919a85eede2f86d84 (Apache-2.0, plik LICENSE), bez zmian.

Dlaczego kopia, a nie zależność git: repozytorium ma ponad 1 GB modeli, a wersja 0.1.0 z crates.io
jest starsza (inne API, brak podpowiadania słów). Aktualizacja: podmień `src/` i `Cargo.toml`
i sprawdź, czy modele z rewizji `REV` w `src/tiny.rs` nadal się wczytują.
