# Projekt 2: Przygotowanie formatu pliku

Marta Hering-Zagrocka, 448197


---

Projekt implementuje format pliku kolumnowego (`.isbd`), który będzie służyć do składowania danych na dysku w analitycznym systemie DBMS. Format obsługuje trzy typy kolumn: INT64 (liczba całkowita 64-bitowa ze znakiem), BOOLEAN (wartość logiczna) oraz VARCHAR (napis o zmiennej długości), przy czym każdy typ wykorzystuje dedykowaną metodę kompresji dostosowaną do charakteru danych.

---

## Kompilacja i uruchamianie

### Struktura projektu

Projekt składa się z trzech niezależnych komponentów:
- biblioteka (`src/`): warstwa kodowania, formatu pliku oraz obliczania metryk.
- isbd-viewer (`apps/viewer.rs`): wczytuje plik ISBD i wyświetla metryki.
- isbd-generator (`apps/generator.rs`): generuje losowe pliki ISBD do testów.

### Kompilacja

W katalogu `projects/proj2/`:
- `make all`: kompiluje wszystkie komponenty (bibliotekę i oba programy).
- `make lib`: kompiluje wyłącznie bibliotekę.
- `make viewer`: kompiluje wyłącznie program `isbd-viewer`.
- `make generator`: kompiluje wyłącznie program `isbd-generator`.

### Uruchamianie

**Generowanie pliku testowego:**
```bash
./target/release/isbd-generator --output data/generated.isbd   # 10 wierszy
./target/release/isbd-generator --rows 500000 --output data/large.isbd
```

Program akceptuje dwa argumenty:

- `--rows N`: liczba wierszy do wygenerowania, domyślna wartość `10`,
- `--output PATH`: ścieżka do pliku wyjściowego. Domyślnie generator zapisuje losowe dane do `data/sample.isbd`, nadpisując dołączony przykład.

Generator tworzy losowe dane i streamuje je batch po batchu do serializatora (batch po `PAGE_SIZE = 1024` wierszy, ostatni batch może być mniejszy). Symuluje to realistyczne wczytywanie danych.

- **INT64**: wartości „quasi-sekwencyjne" z małymi losowymi deltami (−10…+20), co dobrze testuje kompresję delta + VLE.


- **BOOLEAN**: losowe wartości `true`/`false`.


- **VARCHAR**: losowe napisy ASCII o zmiennej długości (3–12 znaków dla kolumny „name", 10–50 znaków dla „description").

**Wczytywanie pliku i wyświetlanie metryk:**
```bash
./target/release/isbd-viewer data/sample.isbd
```

Program wczytuje plik używając strumieniowego deserializatora, co pozwala przetwarzać pliki większe niż dostępna pamięć RAM. Metryki są obliczane batch po batchu bez ładowania całego pliku do pamięci.

**Przykład wyjścia dla dołączonego `data/sample.isbd`**:
```
Loading file: data/sample.isbd

--- INT64 Metrics ---
Column 'id': average = 591.1000

--- BOOLEAN Metrics ---
Column 'active': binary entropy = 0.9710

--- VARCHAR Metrics ---
Column 'name': ASCII character count = 67
Column 'description': ASCII character count = 273
```

---

## Format pliku ISBD i implementacja

### Format
Format pliku ISBD to własny binarny format kolumnowy inspirowany Apache Parquet. Poniżej układ bieżącej wersji `ISBD2` dla batchy wejściowych do 1024 wierszy.

```
+------------------+
|  Magic "ISBD2"   |  (5 bajtów, identyfikacja formatu)
+------------------+
|  Batch 0, Kol 0  |  (niezależnie skompresowany, do 1024 wierszy)
|  Batch 0, Kol 1  |  
|  ...             |
|  Batch 1, Kol 0  |  
|  ...             |
+------------------+
|  Stopka (Footer) |  (num_rows, num_columns, schematy kolumn z offsetami, rozmiarami i liczbą wierszy stron)
+------------------+
|  Długość stopki  |  (8 bajtów, u64 LE - rozmiar metadanych stopki powyżej)
+------------------+
|  Magic "2DBSI"   |  (5 bajtów, odwrócona sygnatura formatu)
+------------------+
```

Dane są zapisywane batch po batchu (wszystkie kolumny batcha 0, następnie batch 1 itd.), co umożliwia strumieniowy serializator pracujący na iteratorze - każdy batch jest kodowany i zapisywany natychmiast. Kolumny są dzielone na fragmenty po maksymalnie `PAGE_SIZE = 1024` wierszy, każdy skompresowany niezależnie. W obrębie batcha serializator zapisuje wszystkie strony pierwszej kolumny, potem wszystkie strony drugiej itd. Stopka przechowuje offsety oraz liczbę wierszy per page, pozwalając deserializatorowi użyć `seek()` do bezpośredniego dostępu do dowolnego page'a bez ładowania całej kolumny.

### Format ISBD2

W pierwotnej wersji plik miał sygnatury `ISBD1` i `1DBSI`. Wewnątrz
ramki ZSTD przed każdym napisem `VARCHAR` występowała jego długość
kodowana jako ZigZag + VLE. W `ISBD2` sygnatury to `ISBD2` i `2DBSI`,
a strona `VARCHAR` zawiera wspólną tablicę offsetów przed blokiem tekstu.
Czytnik przyjmuje wyłącznie `ISBD2`. Starsze pliki
należy odtworzyć z danych źródłowych bieżącym serializatorem.

### Kompresja w zależności od typu kolumny

#### Delta encoding + VLE dla INT64

Dla kolumn INT64 zastosowano trójetapową kompresję na poziomie page'a:

1. **Delta encoding**: zamiast przechowywać wartości $v_0, v_1, \dots, v_n$, przechowuje się różnice $\Delta_i = v_i - v_{i-1}$ (dla $i=0$: $\Delta_0 = v_0$). Odejmowanie przy kodowaniu i dodawanie przy odtwarzaniu wartości odbywają się modulo $2^{64}$, a wynik jest interpretowany jako `i64`. Dla danych posortowanych lub wolno rosnących (np. identyfikatory, timestampy) delty są małe. Delta jest resetowana na początku każdego page'a - pierwszy wiersz przechowuje pełną wartość, co gwarantuje niezależność page'ów.


2. **ZigZag encoding**: mapuje liczby ze znakiem na bezznakowe.
    Wzór: $(x \ll 1) \oplus (x \gg 63)$. Pozwala to kodować małe liczby ujemne tak samo krótko jak małe dodatnie.


3. **Variable Length Encoding (varint)**: koduje liczbę bezznakową używając 7 bitów na bajt, z 8. bitem jako flagą kontynuacji.

#### Bit-packing dla BOOLEAN

Każda wartość boolean zajmuje dokładnie 1 bit (true = 1, false = 0), pakowany w bajty LSB first. Ostatni bajt może zawierać niewykorzystane bity (padding). Osiąga to 8-krotną redukcję względem standardowego `Vec<bool>`.

#### ZSTD dla VARCHAR

Każda strona `VARCHAR` jest jedną ramką ZSTD. Zawiera `N + 1` offsetów zapisanych jako delty VLE bez znaku, a potem wspólny blok UTF-8. Pierwsza delta to zero, a kolejne odpowiadają długościom napisów w bajtach. Czytnik zna liczbę wierszy `N` ze stopki.

### Reprezentacja w pamięci

Dane w pamięci są przechowywane w formacie SoA, co optymalizuje lokalność cache i umożliwia operacje SIMD. Kolumna `VARCHAR` używa jednego `String` i `Vec<usize>` z offsetami bajtowymi, które wyznaczają zakres każdego napisu. Deserializator czyta plik strumieniowo. Bieżący batch zawiera do jednej zdekodowanej strony na każdą kolumnę. Liczba wierszy na stronie pochodzi z `page_row_counts` w stopce.

### Semantyka batchy i page'ów

Serializator akceptuje batche o różnej liczbie wierszy. Wszystkie batche muszą mieć te same nazwy i typy kolumn w tej samej kolejności, a każda kolumna musi zawierać dokładnie `num_rows` wartości. Podział na page'e zależy od rozmiaru batcha.

| Rozmiar batcha | Serializacja | Deserializacja |
|----------------|--------------|----------------|
| **0** | Batch dostarcza schemat, zapisuje 0 stron | Czytnik zwraca 0 batchy danych dla tej partii |
| **≤ PAGE_SIZE**  | Batch staje się jednym page'em na kolumnę | Zwraca jeden batch - początkowa struktura zachowana 1:1 |
| **> PAGE_SIZE**  | Batch dzieli się na wiele page'ów po maksymalnie 1024 wiersze | Zwraca wiele batchy (po jednym na page) - granice batchy się zmieniają |

Po roundtripie zachowane są wartości i kolejność wierszy.

Plik bez kolumn przechowuje liczbę wierszy w stopce. Czytnik zwraca wtedy partie po maksymalnie 1024 wiersze.

### Wymagania pamięciowe

Stopka zawiera indeks, którego rozmiar rośnie z liczbą stron. Poza stopką i buforami przetwarzania zużycie RAM zależy od trzech czynników.

1. **Liczba kolumn** - na każdą z nich przypada do jednej zdekodowanej strony w bieżącej partii.


2. **Długość napisów VARCHAR** - czynnik zmienny. Rozmiar page'a VARCHAR zależy od całkowitej długości napisów we wszystkich wierszach - dla typowych danych (imiona, opisy itp.) jest to kilka do kilkuset KB.


3. **Rozmiar page'a** - maksymalnie `PAGE_SIZE = 1024` wierszy. Rozmiar strony w bajtach zależy od typu i wartości.

Plik większy od dostępnego RAM można przetworzyć, jeśli bieżący batch, bufory i indeks stron mieszczą się w pamięci.

### Maksymalne rozmiary danych w polach

Format obsługuje bardzo duże pliki:

- **INT64** - pełny zakres i64 (−2⁶³ … 2⁶³−1), kodowany jako delta + ZigZag + varint,
- **BOOLEAN** - 1 bit na wartość,
- **VARCHAR** - offsety na stronie są kodowane jako `u64`. W praktyce rozmiar strony ogranicza pamięć na tekst, offsety i bufory kodowania,
- **liczba wierszy** - pole `u64` w stopce mieści do 2⁶⁴−1. Dla pliku z kolumnami rzeczywisty limit wierszy zależy od liczby stron mieszczących się w indeksie i od `PAGE_SIZE`,
- **liczba kolumn** - ograniczona rozmiarem schematu i indeksu, które muszą zmieścić się w stopce do 64 MiB*,
- **offsety stron w pliku** - pola `u64` mają zakres do 2⁶⁴−1 bajtów (około 16 EiB).

<small>\* Limit 64 MiB dotyczy zakodowanej stopki. Poza schematem zawiera ona po 20 bajtów na stronę każdej kolumny. Czytnik sprawdza rozmiar przed wczytaniem stopki, a serializator przed jej zakodowaniem.</small>

### Bezpieczeństwo transakcyjne

Serializator zapisuje dane do pliku tymczasowego (`.tmp`), opróżnia bufor i po zamknięciu pliku wykonuje `std::fs::rename()`. Ta atomowa operacja POSIX gwarantuje, że jeśli proces upadnie w trakcie zapisu, ostateczny plik `.isbd` pozostaje nienaruszony - na dysku znajduje się albo stary, poprawny plik, albo nic (nigdy uszkodzony plik częściowy). Zapisy na tę samą ścieżkę trzeba wykonywać kolejno. Trwałość po awarii systemu wymaga osobnej synchronizacji pliku i katalogu nadrzędnego.


### Metryki

Program `isbd-viewer` oblicza metryki dla każdego typu kolumny:

**INT64 - Średnia arytmetyczna**

$$\bar{x} = \frac{1}{n}\sum_{i=1}^{n} x_i$$

**BOOLEAN - Entropia binarna**

$$H(p) = -p \cdot \log_2(p) - (1-p) \cdot \log_2(1-p)$$

gdzie $p$ to ułamek wartości `true`.

**VARCHAR - Liczba znaków ASCII**

$$\sum_{i=1}^{n} \text{chars}(s_i)$$

Liczba znaków ASCII we wszystkich napisach. Dla pliku z zerem wierszy viewer wypisuje zera dla wszystkich kolumn.



Metryki są obliczane inkrementalnie - jeden batch na raz, utrzymując bieżące sumy i liczniki bez przechowywania wszystkich wartości w pamięci.

---

## Testy


```bash
make test              # wszystkie testy
make test-unit         # tylko testy jednostkowe
make test-integration  # tylko testy integracyjne
```

**Testy jednostkowe** weryfikują poprawność każdego komponentu kodowania osobno: VLE (varint), delta encoding, bit-packing BOOLEAN, kompresja ZSTD dla VARCHAR, serializacja stopki, obliczanie metryk oraz dostęp na poziomie wiersza (get/set).

**Testy integracyjne** sprawdzają pełne przepływy przez serializację i deserializację: roundtrip z weryfikacją tożsamości danych (małe i duże batche, zmienne rozmiary), przypadki brzegowe (puste stringi, ekstremalne wartości INT64), obsługę błędów (uszkodzony header, obcięte pliki, puste dane), odczyt wielostronicowy oraz metryki strumieniowe. Test odczytu wielostronicowego czyta trzy kolejne batche i sprawdza liczbę wierszy oraz wartości `INT64` w ostatnim batchu.

Test pamięciowy używa Basha i `ulimit -v`, by ograniczyć wirtualną przestrzeń adresową generatora i czytnika osobno do 256 MiB. Generuje plik z 20 mln wierszy i porównuje liczbę oraz nazwy metryk z wynikiem odczytu bez limitu; nie porównuje wartości metryk.

Testy roundtrip teoretycznie mogą ukryć błędy symetryczne, jeśli ten sam błąd występuje zarówno w serializatorze, jak i w deserializatorze. Ryzyko to jest zminimalizowane dzięki testom jednostkowym, które weryfikują surowe bajty kodowania oraz testują funkcje kodowania niezależnie od dekodowania.
