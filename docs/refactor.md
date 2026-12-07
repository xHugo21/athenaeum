# Deuda técnica del port a Rust y plan de refactor

Estado: rama `rust-migration`, commit `ce9032b`. Escrito para retomarlo en frío.

## 1. Por qué el código está así

El port se hizo con una restricción explícita: reproducir la salida de la app Python
**byte a byte** (HTML, JSON, redirecciones, cabeceras y el estado final de la base de datos),
verificada con un comparador de 100 fixtures que ya no existe.

Esa restricción explica casi todo lo que hoy parece raro:

- filtros de plantilla escritos a mano (`truncate`, `round` bancario, `read_hm`, `comma`,
  `ts_date`, `day_fmt`, `tojson` con los separadores de Python, escapado HTML propio),
- los diez cuerpos `422` de FastAPI calcados, con su `loc`/`msg`/`type`,
- un `impl Object` para poder pasar fechas de verdad a las plantillas (`c.isoformat()`, `c.day`),
- `quote_url` con el juego de caracteres de Starlette,
- `ATHENAEUM_STATIC_V` y `ATHENAEUM_NOW` como costuras para fijar el reloj y el cache-buster
  (`ATHENAEUM_STATIC_V` ya se retiró al pasar a hash de contenido).

La restricción ya no aplica: Python se borró en `409fe5c` y el comparador en `ce9032b`.
Lo único que queda atado a la referencia Python son los datos de `tests/fixtures/`
(parser KOReader y migraciones), que se quedan como casos congelados.

## 2. De dónde salen las líneas (medido con `git diff --shortstat main..HEAD`)

`112 files changed, 9592 insertions(+), 4451 deletions(-)`

| Bloque | Líneas |
|---|---|
| `Cargo.lock` (generado) | +2.135 |
| `tests/fixtures/` (datos de test) | +1.470 |
| `src/*.rs` (la app) | +4.729 |
| `tests/*.rs` | +1.186 |
| config y docs (`Cargo.toml`, `.gitignore`, README, Dockerfile) | +72 |
| `app/*.py` (borrado) | −2.027 |
| `tests/test_app.py` (borrado) | −1.856 |
| `pyproject.toml` + `uv.lock` (borrado) | −525 |
| `templates/`, `static/` | 0 (renames) |

Código contra código: **2.027 líneas de Python → 4.729 de Rust (×2,3)**.

| Python en `main` | Rust hoy |
|---|---|
| `books.py` 724 (incluye stats y calendario) | `books.rs` 941 + `stats.rs` 692 |
| `vocabulary.py` 227 | `vocabulary.rs` 535 |
| `annotations.py` 164 | `annotations.rs` 387 |
| `import_koreader.py` 141 | `import.rs` 373 |
| `api.py` 157 | `api.rs` 365 |
| `covers.py` 126 | `covers.rs` 227 |
| `auth.py` 70 | `auth.rs` 178 |
| `reading.py` 84 | `reading.rs` 167 |
| `koreader.py` 63 | `koreader.rs` 145 |
| `db.py` 168 | `db.rs` 119 |
| `config.py` 61 | `config.rs` 79 |
| `main.py` 42 | `main.rs` 13 + `app.rs` 100 + `lifespan.rs` 38 |
| — | `templates.rs` 183, `tbr.rs` 82, `lib.rs` 16 |

Las cuatro causas, por peso:

1. **Plomería de SQL (~40% del exceso).** Python hace `dict(row)` y `r["title"]`; en Rust cada
   columna es `row.get::<_, Option<i64>>(2)?`, cada consulta arma `params![...]` y cada `NULL`
   necesita su `Option`. Hay 56 consultas preparadas o `query_row` en `src/`.
2. **Lo que Python heredaba gratis.** jinja2 (filtros y escapado), FastAPI (multipart y cuerpos
   de validación), Pillow (paleta de portadas), `calendar`/`datetime` (rejilla del mes y
   formateo). Todo eso aquí es código propio.
3. **Contextos tipados.** Python pasa un `dict` con lo que sea; cada vista Rust declara su struct
   (`IndexCtx`, `CalendarCtx`, `Week`, `Cell`, `Event`) para que serde lo serialice.
4. **Ceremonia del lenguaje**: `use`, `#[derive]`, `impl`, `.get("x").and_then(Value::as_str)`,
   `Option`/`Result` explícitos.

## 3. Red de seguridad actual (condición previa para tocar nada)

`cargo test` → 25 tests:

- `tests/http.rs` (15): comportamiento sobre el router en memoria, un SQLite temporal por test.
  Índice y filtros, ficha y velocidad/tiempo restante, mutaciones del libro, alta con validación,
  stats y calendario, anotaciones (markdown y formularios), vocabulario, tbr, portadas, borrar
  stats y recalcular, APIs JSON y descarga de BD, import del plugin, subida de KOReader, login.
- `tests/templates.rs` (2): renderiza las 17 plantillas y falla si alguna no compila o no renderiza.
- `tests/migrations.rs` (1) y `tests/reading.rs` (7): datos de `tests/fixtures/`.

Lo que **no** cubren: el HTML exacto, el CSS y el JS. Al soltar la paridad, cualquier cambio que
toque plantillas exige mirar a mano las páginas afectadas (calendario, stats, ficha de libro).

## 4. Inventario de refactor, en tajadas

Estimación conservadora: **−450 a −550 líneas**; hasta −700 si se simplifican los contextos.

### T1 — Helper de base de datos y de errores (−100)
Hoy: 37 `db::open` repartidos (`books.rs` 14, `covers.rs` 5, `vocabulary.rs` 5,
`annotations.rs` 4, `tbr.rs` 3, `api.rs` 2, `import.rs` 2, `stats.rs` 2), cada uno con su
`match` de tres líneas para devolver un 500.
Hacer: un `type DbResult<T>` y un `impl IntoResponse for DbError`, más `fn open() -> Result<Connection, DbError>`
que envuelva `db::open(&config::db_path())`. Los handlers quedan en `?`.
Criterio: cero `match db::open` en los handlers; `cargo test` verde.

### T2 — Errores de formulario sin calcar FastAPI (−150)
Hoy: 10 `validation_error(...)` (`books.rs` 5, `vocabulary.rs` 3, `annotations.rs` 1, `tbr.rs` 1)
que reproducen `{"detail":[{"type":"missing","loc":["body","title"],…}]}`, más el parseo manual
que imita a Pydantic (`isdigit()`, defaults de `Form(...)`, `int_parsing`, `float_parsing`).
Hacer: devolver `400` con `{"error": "…"}` o texto, y validar con `Option`/parseo simple.
Hallazgo que lo desbloquea: **nadie consume ese `detail`**. El plugin Lua solo lee
`response["error"]` (`athenaeum.koplugin/athenaeum_call_api.lua:73`); los
400 del plugin ya devuelven esa forma. No hay otro cliente.
Criterio: los formularios siguen rechazando lo mismo, con un cuerpo distinto; tests actualizados.

### T3 — Filtros de plantilla a favor de valores ya formateados (−100)
Hoy: 8 filtros y 1 test propios en `templates.rs` (183 líneas), usados 45 veces en plantillas:
`read_hm` 12, `tojson` 11, `round` 10, `day_fmt` 5, `comma` 4, `ts_date` 2, `truncate` 1.
Hacer: pre-formatear en Rust y pasar strings listos (`secs_label`, `added_label`, `day_label`…).
Se van `read_hm`, `comma`, `ts_date`, `day_fmt`, `truncate` y probablemente `round`, y las
plantillas quedan tontas. `tojson` se queda o se sustituye por un JSON ya serializado pasado como
string de confianza.
Alternativa a valorar: `minijinja-contrib` tiene módulo de compatibilidad con Python. Añadirlo es
viable (crates.io responde), pero **su cobertura exacta no está verificada**: comprobar si trae
`truncate`/`round` antes de meter una dependencia más.
Criterio: `templates.rs` por debajo de 80 líneas; las 17 plantillas siguen renderizando.

### T4 — Fechas sin `impl Object` (−80)
Hoy: `PyDate` en `stats.rs` existe solo para que la plantilla del calendario pueda hacer
`c['date'].isoformat()` y `c['date'].day`.
Hacer: calcular en Rust `day_iso`, `day_number` y la etiqueta, y pasarlos como campos.
Se va el `impl Object` (la pieza más exótica del repo) y los structs `Cell`/`Week` se simplifican.
Criterio: calendario idéntico a ojo, sin `Object` en el código.

### T5 — APIs externas con structs (−60)
Hoy: `api.rs` encadena `Value::get`/`as_str`/`as_array` para OpenLibrary y Google Books.
Hacer: `#[derive(Deserialize)]` por endpoint con `Option` y `#[serde(default)]`, y quedarse con
lo que importa. Menos código y menos agujeros de tipos.
Criterio: los tests de `/api/search` (los que se conserven) pasan; añadir uno por fuente.

### T6 — Errores de subida sin percent-encoding propio (−25)
Hoy: `import.rs` construye `/?error=<mensaje>` y codifica a mano con `quote_url`.
Hacer: redirigir con un código (`/?error=not-a-database`) y traducirlo en la plantilla.
Criterio: el mensaje sigue siendo claro para el usuario; `quote_url` fuera.

### T7 — SQL repetido (−30)
Hoy: `SELECT * FROM books WHERE id=?` aparece en 4 sitios y el patrón
`annotations WHERE book_id=? AND datetime=? AND page_ref=?` en 3.
Hacer: dos helpers junto a `rows`/`first_row`.
Criterio: una sola definición de cada consulta.

## 5. Lo que no se toca, y por qué

- **`rows()`/`first_row()` con `serde_json::Value`.** Tipar cada consulta daría *más* código
  (struct por consulta) y no evita ningún error que los tests no cacen ya.
- **`reading.rs`** (agregados y índice de libros): es lógica de dominio, no plomería.
- **`koreader.rs`** (145 líneas): la pieza mejor probada del repo, con 16 casos en
  `tests/fixtures/reading/koreader/`. No tocar sin motivo.
- **`schema.sql` y las migraciones**: cualquier cambio aquí invalida `tests/fixtures/migrations/`.

## 6. Secuencia y riesgo

1. No mezclar con la release: v0.3.0 primero, refactor después (una release no lleva un refactor
   dentro, y el tag puede necesitar un rollback limpio).
2. Orden recomendado, por renta y por riesgo:
   **T1 + T2** (mecánico, toca todos los handlers) → **T3 + T4** (plantillas y calendario, exige
   revisión visual) → **T5 + T6 + T7** (aislado).
3. Una tajada por commit, con este checklist:
   - `wc -l src/*.rs | tail -1` antes y después (apuntarlo en el mensaje del commit),
   - `cargo test` verde,
   - `cargo build --release --locked`,
   - arrancar con una copia de `prod.db` y mirar a mano las páginas tocadas,
   - nada de datos de `prod.db` en el commit.
4. Estimación: una sesión por tajada; T1+T2 son las de mayor renta y menor sorpresa.

## 7. Cómo medir que mereció la pena

El conteo de líneas es síntoma, no objetivo. Los indicadores que importan:

- implementaciones propias de cosas estándar: escapado HTML, percent-encoding y objeto-fecha
  deberían ser **cero**;
- `src/templates.rs` por debajo de 80 líneas;
- ningún handler con su propio `match` de apertura de base de datos;
- `cargo test` verde y las 17 plantillas renderizando;
- `src/` total por debajo de ~4.100 líneas (hoy 4.640).

## 8. Pendientes abiertos (decisiones, no deuda)

- **v0.3.0**: subir `version` en `Cargo.toml`; `.github/workflows/release.yml` falla si el tag y
  `Cargo.toml` no coinciden. `pyproject.toml` ya no existe.
- **Embeber plantillas y estáticos** (opción B, descartada por ahora): daría un binario
  autocontenido y quitaría la dependencia del directorio de trabajo, a cambio de recompilar para
  cambiar un texto. Revisitar solo si se distribuye el binario fuera de Docker.
- **Costuras de test en runtime**: `ATHENAEUM_NOW` (reloj fijo) y `ATHENAEUM_STUB_HTTP` (reescribe
  las URLs salientes al stub del test). Se quedan mientras haya tests que las usen; si se quiere
  cerrar la superficie, pasarlas a parámetros del router.
- **Restos locales sin trackear**: `seed.py`, `prod.db`, `athenaeum.db`, `test.db`, `covers/`,
  `DESIGN.md`, `PRODUCT.md`. Borrables cuando no hagan falta.

## 9. Comandos

```sh
export PATH="$HOME/.cargo/bin:$PATH"

cargo test                                   # 25 tests
cargo run --release                          # :8000 con ./athenaeum.db
ATHENAEUM_DB=/tmp/copia/athenaeum.db \
  ATHENAEUM_PORT=8099 ATHENAEUM_PASSWORD=hunter2 \
  ./target/release/athenaeum                 # contra una copia de prod.db

# auditoría de líneas por bloque
git diff --numstat main..HEAD | awk -F'\t' '{a[$3]+=$1; d[$3]+=$2}
  END {for (p in a) printf "%-40s +%-6d -%-6d\n", p, a[p], d[p]}' | sort -k2 -rn | head -20

# medir una tajada
wc -l src/*.rs | tail -1
```
