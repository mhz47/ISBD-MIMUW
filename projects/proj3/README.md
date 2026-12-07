# Projekt 3: Wczytywanie danych z pliku CSV

Marta Hering-Zagrocka, 448197

---

## Kompilacja i uruchamianie

### Uruchomienie na Linuksie

Polecenia należy wykonać z katalogu `projects/proj3`.

```bash
make
ISBD_ADDR=127.0.0.1:8080 ./target/release/isbd-server
```

Domyślny adres to `0.0.0.0:8080`, a katalog bazy to `./db`. Adres i katalog należy ustawić zmiennymi `ISBD_ADDR` i `ISBD_DATA_DIR`. Katalog bazy obsługuje jedna instancja serwera. Samą bibliotekę buduje `make lib`.

### Docker

Serwer działa domyślnie jako UID i GID `10001`. Obraz przygotowuje katalog `/var/lib/isbd` dla tego użytkownika, a Docker przenosi jego uprawnienia na nowy wolumen. Zamontowany CSV musi być czytelny dla UID `10001`.

```bash
make docker
docker volume create isbd-data
docker run --rm --name isbd-proj3 -p 127.0.0.1:8080:8080 \
  --mount "type=bind,source=$(realpath ../../pit/tables/types_test/data.csv),target=/data/types_test.csv,readonly" \
  --mount type=volume,source=isbd-data,target=/var/lib/isbd \
  isbd-mimuw-db:latest
```

Do ponownego uruchomienia należy użyć tego samego wolumenu, aby zachować tabele. Przykład montuje CSV pod `/data`, wystawia port lokalnie i zapisuje dane bazy w osobnym wolumenie.

Katalog hosta montowany jako katalog bazy musi być zapisywalny przez użytkownika serwera. Budowa wieloetapowa kopiuje do obrazu uruchomieniowego samą binarkę. `.dockerignore` ogranicza kontekst do źródeł i plików Cargo potrzebnych do budowy z proj2 i proj3.

Serwer zakłada zaufanych klientów. Udostępnia zwykły HTTP bez uwierzytelniania i wbudowanego TLS. `sourceFilepath` oznacza ścieżkę w systemie plików serwera, rozwiązywaną z jego uprawnieniami. Montowanie pod `/data` jest konwencją uruchomienia, a dostęp do innych ścieżek określają uprawnienia i izolacja kontenera.

### Przykład

```bash
curl -X PUT http://127.0.0.1:8080/table -H 'Content-Type: application/json' \
  -d '{"name":"types_test","columns":[{"name":"int_col","type":"INT64"},{"name":"varchar_col","type":"VARCHAR"}]}'

curl http://127.0.0.1:8080/query -H 'Content-Type: application/json' \
  -d '{"queryDefinition":{"sourceFilepath":"/data/types_test.csv","destinationTableName":"types_test","doesCsvContainHeader":true}}'
```

Przy uruchomieniu lokalnym należy użyć ścieżki `../../pit/tables/types_test/data.csv`. `PUT /table` i `POST /query` zwracają ID jako napis JSON. W ścieżce URL należy użyć go bez cudzysłowów. Stan zapytania zwraca `GET /query/{queryId}`, a przyczynę błędu — `GET /error/{queryId}`.

```bash
curl http://127.0.0.1:8080/query -H 'Content-Type: application/json' \
  -d '{"queryDefinition":{"tableName":"types_test"}}'
```

`SELECT` zwraca wszystkie kolumny tabeli. `rowLimit` ogranicza liczbę wierszy tylko podczas pobierania wyniku. Projekcja kolumn i `limitClause` w definicji zapytania nie należą do obsługiwanego zakresu proj3. Po `COMPLETED` należy zastąpić `QUERY_ID` ID zapytania. Żądanie pobiera jeden wiersz i zwalnia wynik.

```bash
curl -X GET http://127.0.0.1:8080/result/QUERY_ID -H 'Content-Type: application/json' \
  -d '{"rowLimit":1,"flushResult":true}'
```

---

## Kontrakt

### Tabele i HTTP

- Zadanie wymaga unikatowej nazwy tabeli i unikatowych nazw kolumn w jej obrębie. Zgodnie z PIT v1 `PUT /table` wymaga niepustej nazwy tabeli i co najmniej jednej kolumny. Pusta nazwa kolumny jest dopuszczalna. Nowe tabele przyjmują typy `INT64` i `VARCHAR`. Kolumn `BOOLEAN` nie można tworzyć ani importować przez `COPY`, ale istniejące tabele tego typu można odczytywać przez `SELECT`.

- `PUT /table` tworzy tabelę, `GET /tables` zwraca listę tabel, `GET /table/{tableId}` zwraca jej schemat, a `DELETE /table/{tableId}` ją usuwa.

- `PUT /table` i `POST /query` przyjmują JSON. Błędna składnia lub walidacja żądania zwraca `problems`. `GET /query/{queryId}` zwraca definicję i stan, `GET /queries` historię bieżącego uruchomienia, a `GET /error/{queryId}` przyczynę stanu `FAILED`.

- Błędy wewnętrzne serwera, np. nieudany zapis katalogu lub otwarcie pliku wyniku, zwracają `500`. Błędy wykonania przyjętego zapytania są natomiast raportowane jako `FAILED`, ponieważ niepowodzenie dotyczy zadania asynchronicznego, a nie obsługi żądania HTTP. OpenAPI nie wymienia `500` - przy wymaganiu ścisłej zgodności kod można zmienić na `400`, ale byłoby to mylące, bo sugerowałoby błąd po stronie klienta zamiast awarii serwera.

- `GET /system/info` zwraca `version`, `author`, `uptime` w sekundach i `interfaceVersion` (`1.0.0`).

### COPY i CSV

`sourceFilepath` i `destinationTableName` określają `COPY`. Niepoprawne lub niepełne żądanie zostaje odrzucone przed rejestracją.

- Źródło musi być zwykłym plikiem czytelnym dla serwera. CSV jest parsowany przez `csv-core`, a pola mapowane na kolumny muszą być UTF-8. Początkowy BOM jest pomijany.

- Domyślnie plik nie ma nagłówka, a `doesCsvContainHeader: true` pomija pierwszy rekord. Bez `destinationColumns` pola mapują się pozycyjnie i ich liczba musi odpowiadać liczbie kolumn. Przy mapowaniu lista musi wymieniać każdą kolumnę dokładnie raz. Nieznane i powtórzone nazwy dają 400, a nadmiarowe pola są pomijane tylko przy mapowaniu. Wszystkie rekordy muszą mieć tę samą szerokość.

- Błąd mapowania lub nieznana tabela odrzuca żądanie. Błąd parsera, odczytu, szerokości lub konwersji kończy przyjęte zapytanie jako `FAILED`. Błąd przed publikacją nie zmienia poprzednich wierszy i usuwa nieopublikowane dane. Pusty plik lub sam nagłówek kończy się powodzeniem bez pliku danych.

### SELECT i odczyt wyniku

- `SELECT` wymaga `tableName`, zwraca wszystkie wiersze i wszystkie kolumny w kolejności schematu. `columnClauses`, `limitClause`, `whereClause` oraz `orderByClause` nie są obsługiwane i powodują błąd 400. Nieznana tabela tak samo. Wiersze można ograniczyć wyłącznie przez `rowLimit` przy pobieraniu (nie zmienia to wykonania zapytania).

- `GET /result/{queryId}` zwraca tablicę obiektów z `rowCount` i `columns`, pusty wynik to `[]`. Przy niepustym wyniku `rowLimit: 0` zwraca pustą partię. Domyślnie pobiera całość, a `rowLimit` ogranicza tylko bieżący odczyt. `flushResult: true` zwalnia wynik po otwarciu strumienia, otwarty strumień zachowuje dostęp do pliku do końca odpowiedzi.

---

## Przechowywanie i zasoby

### Katalog i migawki

- Trwały katalog JSON przechowuje schematy i pliki danych `ISBD2`. Import i skanowanie korzystają z biblioteki proj2.

- `catalog.lock` ogranicza katalog bazy do jednej instancji. Zmiany są serializowane i publikowane po utrwaleniu.

- `SELECT` korzysta z migawki katalogu utworzonej przy przyjęciu. `COPY` publikuje pliki danych razem z katalogiem.

- Do zachowania danych po restarcie wymagany jest trwały wolumen.

### Współbieżność i kolejki

- `COPY` i `SELECT` korzystają ze wspólnej puli czterech workerów. Pobieranie gotowych wyników odbywa się poza pulą.

- Limit czterech workerów jest ostrożnym domyślnym ustawieniem ograniczającym nakładanie się szczytów zużycia pamięci. W realnym wykorzystaniu dobór powinien zależeć od dostępnej pamięci, rozmiaru i rodzaju danych oraz proporcji równoległych operacji `COPY` i `SELECT`. Wartość należy stroić na reprezentatywnym obciążeniu, porównując czas wykonania i szczyt pamięci przy docelowym limicie zasobów. Więcej workerów może zwiększyć przepustowość, ale też presję na pamięć i dysk.

- Przyjęte zapytania działają dalej po zamknięciu połączenia HTTP.

### Import i skanowanie

- `COPY` strumieniuje CSV i zapisuje dane w kolumnowym formacie `ISBD2`.

### Zapis i retencja wyników

- Wyniki `SELECT` zapisuje się na dysku jako kolumnowo grupowane wartości JSON rozdzielone znakami nowej linii. To kompromis między zużyciem pamięci, rozmiarem wyniku i łatwością strumieniowego zapisu oraz odczytu. To rozwiązanie tylko na potrzeby projektu 3 - do typowanych wyników pośrednich w projekcie 4 lepiej będzie się nadawać `.isbd`.

- Gotowe wyniki pozostają dostępne do `flushResult: true` lub restartu. Wyniki z poprzedniego uruchomienia są usuwane przy starcie.

---

## Testy

Polecenia należy wykonać z katalogu `projects/proj3`. Test kontenerowy wymaga Pythona 3. Sprawdza domyślny UID i GID procesu serwera, import z zamontowanego CSV i odczyt danych po restarcie na tym samym wolumenie.

```bash
make test
(cd ../proj2 && make test)
make test-docker IMAGE=isbd-proj3:verify
cd ../../pit
go test -count=1 -v ./tests -interface-version=1 -db-run-docker=true \
  -db-memory=268435456 -db-image=isbd-proj3:verify
```

Testy jednostkowe sprawdzają m.in. parsowanie i walidację CSV, planowanie zapytań, trwały katalog oraz zapis i strumieniowy odczyt wyników.
Testy integracyjne obejmują przepływy API dla tabel, `COPY` i `SELECT`, w tym błędne żądania, błędy wykonania, trwałość po restarcie i współbieżność operacji.

Dla własnego serwera należy ustawić `-db-run-docker=false`, `-db-hostname` i `-db-port`, zamontować dane PIT pod `/data/tables` oraz skonfigurować limit pamięci.
