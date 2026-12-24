# Thread raggruppati per worktree: piano di sviluppo

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** nella barra laterale dei thread, dividere ogni progetto in worktree richiudibili, con branch attuale, indicatori di stato e creazione diretta dei thread.

**Architecture:** la logica pura (chiavi, ordinamento, conteggi) sta in un nuovo modulo del crate `sidebar`. `rebuild_contents` la usa per inserire nell'elenco una nuova voce `ListEntry::WorktreeHeader` prima delle righe del suo gruppo. I gruppi chiusi e i pallini non ancora visti sono salvati in `SerializedSidebar`.

**Tech Stack:** Rust, GPUI, test `#[gpui::test]` con `FakeFs`.

**Spec:** `docs/superpowers/specs/2026-12-24-thread-per-worktree-design.md`

## Global Constraints

- Modifiche solo in `crates/sidebar`, più le due righe di avviso in cima a `README.md`: ci sono già, non vanno mai rimosse.
- Regole di `AGENTS.md`: niente `unwrap()` o indici non controllati nel codice di produzione, niente `let _ =` su operazioni che possono fallire, commenti solo per spiegare un perché non ovvio.
- Testi nuovi in italiano: "Cartella principale", "nessun branch".
- Un worktree è identificato da host e cartelle del thread, non dal nome.
- L'intestazione compare solo se il progetto ha almeno due worktree.
- Notifiche di sistema, suoni e menu del "+" del progetto restano invariati.
- Test: `cargo test -p sidebar <nome>`. Lint: `./script/clippy -p sidebar`. La prima compilazione è lunga: lanciarla in background.
- Commit in italiano con prefisso `sidebar:`, come nella cronologia del fork.

## Review Focus

- **Worktree cancellato dal disco ma ancora in elenco:** non deve nascere un thread nella cartella principale. `find_or_create_workspace` ripiega lì senza avvisare. (Task 5)
- **Riavvio con l'archivio dei thread non ancora caricato:** i pallini salvati non devono andare persi al primo aggiornamento. (Task 6)
- **Thread che finisce dentro un worktree chiuso:** il pallino deve restare anche negli aggiornamenti successivi. (Task 4)
- **Repository bare:** la cartella bare non deve comparire come worktree vuoto. (Task 3)
- **Stesso percorso su host diversi:** chiudere il worktree locale non deve chiudere quello remoto. (Task 1)

## File

| File | Responsabilità |
|---|---|
| Crea `crates/sidebar/src/worktree_groups.rs` | Tipi e logica pura: chiave, branch, conteggi, raggruppamento. Con i suoi test unitari. |
| Modifica `crates/sidebar/src/sidebar.rs` | Voci dell'elenco, disegno, azioni, salvataggio. |
| Modifica `crates/sidebar/src/sidebar_tests.rs` | Test di comportamento. |

## Test esistenti

`visible_entries_as_strings` deve **saltare** le righe `WorktreeHeader`, così i test attuali continuano a verificare i thread. Un'aspettativa esistente si cambia solo se il nuovo ordine per worktree la spiega, e il motivo va scritto nel messaggio di commit. Gli indici di `selection` nei progetti con più worktree vanno invece aggiornati, perché le intestazioni occupano una posizione.

---

### Task 1: Logica di raggruppamento

**Files:** Crea `crates/sidebar/src/worktree_groups.rs`; modifica `crates/sidebar/src/sidebar.rs` (`mod worktree_groups;`).

**Interfaces — Produces** (tutto `pub(crate)`):

```rust
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct WorktreeKey { host: Option<RemoteConnectionOptions>, folder_paths: PathList }

#[derive(Clone, Debug, PartialEq, Eq)]
enum WorktreeBranch { Named(SharedString), Detached, Unknown }

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct StatusCounts { waiting: usize, errors: usize, finished: usize, running: usize }
impl StatusCounts {
    fn record(&mut self, status: AgentThreadStatus, is_notified: bool);
}

struct WorktreeRows<T> { folder_paths: PathList, rows: Vec<T> }

fn group_by_worktree<T>(
    rows: Vec<T>,
    known_worktrees: &[PathList],
    main_paths: &PathList,
    folder_paths: impl Fn(&T) -> &PathList,
    activity: impl Fn(&T) -> DateTime<Utc>,
) -> Vec<WorktreeRows<T>>;
```

- `record`: `WaitingForConfirmation` → `waiting`, `Error` → `errors`, `Running` → `running`. Se `is_notified`, aggiunge anche 1 a `finished`. Gli altri stati non contano.
- `group_by_worktree` mantiene l'ordine di `rows` nei gruppi. Ordina i gruppi così: `main_paths`, poi quelli con righe per attività più recente, infine i vuoti in ordine alfabetico per nome della cartella, senza distinguere le maiuscole. A parità decide il percorso.
- `main_paths` compare solo se è in `known_worktrees` o ha righe. I worktree noti ripetuti contano una volta.

- [ ] **Step 1: scrivere i test** in `mod tests` dello stesso file. Righe di prova: `(PathList, i64)`, con i secondi come attività; `paths("/x")` crea un `PathList` di una cartella.
  - `groups_main_first_then_recent_then_empty`: righe `[("/wt/old", 1), ("/wt/new", 9), ("/zed", 0)]`, noti `["/zed", "/wt/zeta", "/wt/Alfa", "/wt/new"]`, main `/zed`. Cartelle attese: `["/zed", "/wt/new", "/wt/old", "/wt/Alfa", "/wt/zeta"]`.
  - `keeps_empty_main_first`: riga `("/wt/a", 5)`, noti `["/zed"]`. Atteso: `["/zed", "/wt/a"]`, primo gruppo senza righe.
  - `omits_main_when_unknown_and_empty`: riga `("/wt/a", 5)`, nessun noto. Atteso: `["/wt/a"]`.
  - `status_counts_keep_every_state`: registrando `Running`, `WaitingForConfirmation`, `Error` non notificati e `Completed` notificato, atteso `StatusCounts { waiting: 1, errors: 1, finished: 1, running: 1 }`.
  - `worktree_key_distinguishes_hosts`: stesse cartelle, `host: None` e host `Mock`: `assert_ne!`.
- [ ] **Step 2:** `cargo test -p sidebar worktree_groups` → non compila, i tipi mancano.
- [ ] **Step 3:** implementare tipi e funzioni.
- [ ] **Step 4:** stesso comando → 5 test superati.
- [ ] **Step 5:** commit `sidebar: logica di raggruppamento per worktree`.

---

### Task 2: Intestazioni richiudibili con il branch

**Files:** `sidebar.rs` (`ListEntry`, `EntryShape`, `Sidebar`, `rebuild_contents`, `push_entries_by_display_time`, `render_list_entry`, `render_thread`, `render_terminal`, `confirm` e ogni `match` su `ListEntry`); `sidebar_tests.rs`.

**Interfaces**
- Consumes: Task 1.
- Produces:

```rust
#[derive(Clone)]
struct WorktreeHeader {
    key: WorktreeKey,
    project_key: ProjectGroupKey,
    label: SharedString,
    label_highlights: Vec<usize>,
    branches: Vec<WorktreeBranch>,   // una per cartella, senza ripetizioni
    branch_highlights: Vec<usize>,   // posizioni nel testo di branch_label()
    tooltip: SharedString,           // branch completo e percorsi
    entry_count: usize,
    status: StatusCounts,
}
impl WorktreeHeader {
    fn is_empty(&self) -> bool;                      // entry_count == 0
    fn branch_label(&self) -> Option<SharedString>;  // nomi uniti da ", "; "nessun branch"; None se tutte Unknown
}
// ListEntry::WorktreeHeader(WorktreeHeader)
// EntryShape::WorktreeHeader(WorktreeKey)
// Sidebar.collapsed_worktrees: HashSet<WorktreeKey>
fn is_worktree_collapsed(&self, key: &WorktreeKey) -> bool;
fn set_worktree_expanded(&mut self, key: &WorktreeKey, expanded: bool, cx: &mut Context<Self>); // chiama anche serialize
fn toggle_worktree_collapse(&mut self, key: &WorktreeKey, cx: &mut Context<Self>);
fn render_worktree_header(&self, ix: usize, header: &WorktreeHeader, is_focused: bool, cx: &mut Context<Self>) -> AnyElement;
```

**Decisioni**
- La chiave usa l'host del progetto e `metadata.folder_paths()`.
- Etichetta: "Cartella principale" se le cartelle coincidono con `group_key.path_list()`, altrimenti i nomi di `worktree_info_from_thread_paths` uniti da ", ".
- Branch: `branch_by_path` diventa `HashMap<PathBuf, WorktreeBranch>`. Un `Repository` senza branch è `Detached` solo se ha `head_commit`, altrimenti `Unknown`: evita di mostrare "nessun branch" durante il caricamento. Un worktree collegato senza `ref_name` è `Detached`. Un percorso assente è `Unknown`. A `worktree_info_from_thread_paths` si passano solo i `Named`.
- Un worktree chiuso non mette le sue righe in `entries`, ma aggiunge comunque i loro id a `current_session_ids` e `current_thread_ids`, altrimenti le notifiche verrebbero scartate.
- Sotto un'intestazione, `render_thread` e `render_terminal` passano `worktrees` vuoto a `ThreadItem`. I dati restano nella voce, perché li usa il selettore Ctrl+Tab.
- Con le intestazioni presenti il progetto non mostra "No threads yet".
- Le righe dei worktree chiusi sono escluse da Ctrl+Tab e da "thread successivo", come già accade per i progetti chiusi.

- [ ] **Step 1: aggiungere l'helper di test** `worktree_rows_as_strings(&sidebar, cx) -> Vec<String>`:
  - progetto: `v [project]` oppure `> [project]`;
  - worktree: `  v Etichetta | branch | N`, con `>` se chiuso e `-` se vuoto; senza branch noto la parte centrale è `?`;
  - se ci sono stati, in coda ` | waiting=1 errors=1 finished=1 running=1`, solo quelli diversi da zero e in quest'ordine;
  - thread e terminali: `    Titolo`.

  E `init_worktree_sidebar_test(cx)`: `/project` sul branch `main` (`FakeFs::set_branch_name`), worktree `/wt/alfa` su `alfa` e `/wt/beta` con `ref_name: None`, scansioni Git completate.
- [ ] **Step 2: scrivere i test**
  - `test_worktree_headers_group_threads`: "Main" in `/project` (1 gen 2024), "Alfa" in `/wt/alfa` (2 gen), "Beta" in `/wt/beta` (3 gen). Atteso:

    ```rust
    vec![
        "v [project]",
        "  v Cartella principale | main | 1", "    Main",
        "  v beta | nessun branch | 1", "    Beta",
        "  v alfa | alfa | 1", "    Alfa",
    ]
    ```
  - `test_single_worktree_project_has_no_worktree_header`: repository senza worktree collegati e un thread. Atteso: `["v [project]", "    Main"]`.
  - `test_worktree_header_follows_branch_change`: dopo `set_branch_name(.., Some("nuovo"))` la riga diventa `  v Cartella principale | nuovo | 1`.
  - `test_collapsed_worktree_hides_only_its_rows`: chiudendo alfa, la riga è `  > alfa | alfa | 1`, "Alfa" sparisce, "Main" e "Beta" restano. Riaprendo si torna all'elenco iniziale.
  - `test_terminals_are_grouped_by_worktree`: un terminale salvato in `/wt/alfa` sta sotto `alfa`, con conteggio 2 insieme al thread.
- [ ] **Step 3:** `cargo test -p sidebar worktree` → i nuovi test falliscono.
- [ ] **Step 4:** implementare. L'intestazione è alta come quella del progetto, rientrata, con freccia, nome, conteggio se chiusa e branch a destra troncato. Il clic apre e chiude.
- [ ] **Step 5:** `cargo test -p sidebar` → tutto superato, secondo la regola in "Test esistenti".
- [ ] **Step 6:** commit `sidebar: raggruppa i thread per worktree`.

---

### Task 3: Worktree vuoti

**Files:** `sidebar.rs` (`rebuild_contents`, `render_worktree_header`); `sidebar_tests.rs`.

**Interfaces — Produces:** `fn known_worktree_paths(group_key: &ProjectGroupKey, workspaces: &[Entity<Workspace>], cx: &App) -> Vec<PathList>`

**Decisioni**
- Parte da `group_key.path_list()`, poi aggiunge le cartelle dei workspace aperti e i worktree collegati dei workspace con una sola cartella, come fa `linked_worktree_path_lists_for_workspaces`.
- Esclude ogni percorso che un repository segnala con `is_bare`, compresa la cartella principale.
- Testo attenuato e nessuna freccia per i vuoti.

- [ ] **Step 1: scrivere i test**
  - `test_empty_worktrees_are_listed_last`: solo "Main" in `/project`. Atteso: `["v [project]", "  v Cartella principale | main | 1", "    Main", "  - alfa | alfa | 0", "  - beta | nessun branch | 0"]`.
  - `test_empty_main_folder_stays_first`: solo "Alfa" in `/wt/alfa`. La seconda riga è `  - Cartella principale | main | 0`.
  - `test_worktree_added_and_removed_updates_list`: `add_linked_worktree_for_repo` con `/wt/gamma` fa comparire `  - gamma | gamma | 0`; `remove_worktree_for_repo` la toglie.
  - `test_bare_repository_is_not_listed_as_worktree`: worktree `/bare` con `is_bare: true`. Nessuna riga contiene "bare".
- [ ] **Step 2:** `cargo test -p sidebar worktree` → falliscono.
- [ ] **Step 3:** implementare e passare il risultato a `group_by_worktree`.
- [ ] **Step 4:** `cargo test -p sidebar` → tutto superato.
- [ ] **Step 5:** commit `sidebar: mostra anche i worktree senza thread`.

---

### Task 4: Indicatori di stato

**Files:** `sidebar.rs` (`ListEntry::ProjectHeader`, `rebuild_contents`, `render_project_header`, `render_sticky_header`, `render_worktree_header`); `sidebar_tests.rs`.

**Interfaces — Produces**
- `ListEntry::ProjectHeader.status: StatusCounts`, al posto di `has_running_threads`, `waiting_thread_count` e `has_notifications`.
- `fn render_status_indicators(id_prefix: &str, ix: usize, status: StatusCounts) -> impl IntoElement`, usata da entrambe le intestazioni.

**Decisioni**

| Stato | Icona e colore | Suggerimento, singolare / plurale |
|---|---|---|
| `waiting` | `IconName::Warning`, `Color::Warning`, numero | "1 thread aspetta una tua risposta" / "N thread aspettano una tua risposta" |
| `errors` | `IconName::XCircle`, `Color::Error`, numero | "1 thread con un errore" / "N thread con un errore" |
| `finished` | `IconName::Circle`, `Color::Accent`, numero | "1 thread finito da vedere" / "N thread finiti da vedere" |
| `running` | `IconName::LoadCircle` animata, `Color::Muted`, senza numero | "1 thread in esecuzione" / "N thread in esecuzione" |

- Ordine fisso, quello della tabella. Nessuno stato ne nasconde un altro.
- Sul worktree sempre visibili. Sul progetto solo se è chiuso o fissato in alto (`is_collapsed || is_sticky`).
- I terminali con notifica contano in `finished`.
- Con il progetto chiuso i thread non sono caricati: i conteggi vengono da `live_infos` e dagli id del progetto presenti in `notified_threads`.

- [ ] **Step 1: scrivere i test**, seguendo `test_absorbed_worktree_completion_triggers_notification` per avviare e finire un turno, `request_test_tool_authorization` per l'attesa.
  - `test_worktree_header_shows_finished_thread_while_viewing_another`: un thread in alfa parte mentre è attivo quello di `/project`. Prima la riga alfa finisce con `| running=1`, poi con `| finished=1`. Aprendo il thread, `finished` sparisce.
  - `test_finished_indicator_survives_collapsed_worktree`: come sopra con alfa chiuso. Dopo altri due `update_entries` la riga è ancora `  > alfa | alfa | 1 | finished=1`.
  - `test_worktree_header_shows_all_states_together`: in alfa un thread in attesa e uno finito. Atteso `| waiting=1 finished=1`.
  - `test_error_reaches_worktree_header`: un turno che fallisce produce `| errors=1`.
  - `test_collapsed_project_sums_worktree_states`: progetto chiuso, un thread in attesa in `/project` e uno finito in alfa. `status` del progetto è `StatusCounts { waiting: 1, finished: 1, ..Default::default() }`.
- [ ] **Step 2:** `cargo test -p sidebar` → falliscono.
- [ ] **Step 3:** implementare.
- [ ] **Step 4:** `cargo test -p sidebar` → tutto superato.
- [ ] **Step 5:** commit `sidebar: indicatori di stato per worktree e progetto`.

---

### Task 5: Creare un thread da un worktree

**Files:** `sidebar.rs` (`open_workspace_and_create_entry`, `render_worktree_header`, `confirm`, `new_thread_in_group`); `sidebar_tests.rs`.

**Interfaces — Produces:** `fn create_entry_in_worktree(&mut self, key: &WorktreeKey, project_key: &ProjectGroupKey, window: &mut Window, cx: &mut Context<Self>)`

**Decisioni**
- Apre progetto e worktree nella barra, azzera `selection`, poi cerca il workspace con `workspace_for_paths(&key.folder_paths, key.host.as_ref(), cx)`. Se c'è, chiama `create_new_entry`.
- Se non c'è ed è locale, controlla prima le cartelle con `<dyn Fs>::global(cx).metadata`. Se ne manca una, mostra il messaggio e si ferma **prima** di cambiare finestra.
- Poi apre con `find_or_create_workspace` e chiude la finestra di connessione con `dismiss_connection_modal`, sia in caso di successo sia di errore. Prima di creare il thread verifica che `workspace_path_list` coincida con `key.folder_paths`: copre lo stesso ripiego sui progetti remoti.
- Messaggi, con lo stesso `StatusToast` di `show_thread_title_toast`, il cui parametro diventa `impl Into<SharedString>`: "La cartella del worktree «{nome}» non esiste più." e "Non riesco ad aprire il worktree «{nome}»: {errore}".
- "+" con `IconName::Plus` e suggerimento "Nuovo thread in {nome}": al passaggio del mouse, sempre visibile sui vuoti. Il suo clic non apre né chiude il gruppo.
- Su un worktree vuoto, clic sulla riga e Invio chiamano `create_entry_in_worktree`.
- `NewThreadInGroup` usa il worktree della riga selezionata, se c'è; altrimenti si comporta come oggi.

- [ ] **Step 1: scrivere i test**, con un `AgentPanel` nei workspace come in `add_agent_panel`.
  - `test_create_thread_in_open_worktree`: con alfa chiuso nella barra ma aperto come workspace, la chiamata attiva quel workspace, riapre il gruppo e `active_entry` punta a un thread di quel workspace.
  - `test_confirm_on_empty_worktree_opens_it`: Invio su `alfa` vuoto e non aperto. Il workspace attivo ha come unica cartella `/wt/alfa`.
  - `test_create_thread_in_missing_worktree_shows_error`: `/wt/alfa` è in elenco ma cancellato dal disco. Il workspace attivo resta quello di prima, non nascono thread e compare un messaggio.
  - `test_confirm_on_worktree_with_threads_toggles_it`: Invio chiude e riapre, senza creare thread.
- [ ] **Step 2:** `cargo test -p sidebar worktree` → falliscono.
- [ ] **Step 3:** implementare.
- [ ] **Step 4:** `cargo test -p sidebar` → tutto superato.
- [ ] **Step 5:** commit `sidebar: crea un thread direttamente in un worktree`.

---

### Task 6: Salvare gruppi chiusi e pallini

**Files:** `sidebar.rs` (`SerializedSidebar`, `serialized_state`, `restore_serialized_state`, `rebuild_contents`, `update_entries`); `sidebar_tests.rs`.

**Interfaces — Produces**

```rust
#[derive(Serialize, Deserialize)]
struct SerializedWorktreeKey { host: Option<RemoteConnectionOptions>, folder_paths: SerializedPathList }
// SerializedSidebar, entrambi #[serde(default)]:
//   collapsed_worktrees: Vec<SerializedWorktreeKey>
//   notified_threads: Vec<ThreadId>
// Sidebar.restored_notified_threads: HashSet<ThreadId>
```

**Decisioni**
- Gli id ripristinati restano in `restored_notified_threads` finché il loro progetto non viene elaborato. Lì passano in `notified_threads`, prima di calcolare i conteggi e prima della regola che spegne il pallino del thread attivo.
- Un id ripristinato si scarta solo se `ThreadMetadataStore::is_loaded()` e il thread manca o è archiviato.
- Si salva l'unione dei due insiemi. `update_entries` chiama `serialize` quando `notified_threads` cambia.
- Uno stato salvato da una versione precedente, senza i nuovi campi, si carica normalmente.

- [ ] **Step 1: scrivere i test**, sul modello di `test_serialization_round_trip`.
  - `test_collapsed_worktrees_survive_restart`: chiuso alfa e ripristinato in una seconda `Sidebar`, alfa è chiuso e beta aperto.
  - `test_finished_indicator_survives_restart`: ripristinando lo stato con il pallino su "Alfa", la riga alfa finisce con `| finished=1`.
  - `test_finished_indicator_waits_for_thread_store`: ripristino e `update_entries` prima che il thread sia nell'archivio, poi `store.save`. Il pallino compare. Il test usa un archivio con `is_loaded() == false` durante il primo aggiornamento.
  - `test_finished_indicator_of_archived_thread_is_dropped`: id di un thread archiviato, archivio caricato. `has_notifications` è falso e lo stato salvato non contiene più l'id.
  - `test_legacy_sidebar_state_still_loads`: `{"width":420.0}` ripristina la larghezza, senza gruppi chiusi né pallini.
- [ ] **Step 2:** `cargo test -p sidebar` → falliscono.
- [ ] **Step 3:** implementare.
- [ ] **Step 4:** `cargo test -p sidebar` → tutto superato.
- [ ] **Step 5:** commit `sidebar: ricorda worktree chiusi e thread finiti da vedere`.

---

### Task 7: Tastiera e ricerca

**Files:** `sidebar.rs` (`expand_selected_entry`, `collapse_selected_entry`, `toggle_selected_fold`, `fold_all`, `unfold_all`, `neighboring_activatable_entry`, `selected_group_key`, ramo di ricerca di `rebuild_contents`); `sidebar_tests.rs`.

**Decisioni**
- Destra: apre il worktree chiuso; se è aperto passa alla prima riga; su un vuoto non fa nulla.
- Sinistra: da un thread chiude il suo worktree e seleziona l'intestazione; da un worktree aperto lo chiude; da uno chiuso o vuoto seleziona e chiude il progetto. Senza intestazioni di worktree resta il comportamento attuale.
- `ToggleFold` agisce sul worktree della riga selezionata, se c'è, altrimenti sul progetto. "Chiudi tutto" e "Apri tutto" agiscono su progetti e worktree.
- Dopo aver archiviato un thread si cerca il vicino nel worktree, poi nel progetto, poi ovunque.
- Ricerca: un worktree corrisponde per etichetta, nome della cartella o branch. In quel caso mostra tutte le sue righe. Altrimenti mostra solo quelle che corrispondono e, se non ce ne sono, sparisce. Se corrisponde il nome del progetto, mostra tutto. I gruppi chiusi mostrano i risultati senza modificare `collapsed_worktrees`, e il clic sull'intestazione non apre né chiude, come per i progetti.

- [ ] **Step 1: scrivere i test**
  - `test_keyboard_left_collapses_worktree_then_project`: da "Alfa", primo Sinistra → alfa chiuso e selezionato; secondo → progetto chiuso e selezionato.
  - `test_keyboard_right_expands_worktree`: su alfa chiuso lo apre, poi seleziona "Alfa".
  - `test_fold_all_and_unfold_all_include_worktrees`: dopo `FoldAll` e riapertura del solo progetto, tutti i worktree con righe sono `>`; dopo `UnfoldAll` sono `v`.
  - `test_search_matches_branch_of_empty_worktree`: branch di alfa `funzione-x`, nessun thread. Cercando "funzione" l'elenco è `["v [project]", "  - alfa | funzione-x | 0"]`.
  - `test_search_shows_results_in_collapsed_worktree`: alfa chiuso, cercando "Alfa" il thread compare. Svuotando la ricerca, alfa è ancora chiuso.
- [ ] **Step 2:** `cargo test -p sidebar` → falliscono.
- [ ] **Step 3:** implementare.
- [ ] **Step 4:** `cargo test -p sidebar` → tutto superato.
- [ ] **Step 5:** commit `sidebar: tastiera e ricerca per i worktree`.

---

### Task 8: Verifica finale

- [ ] **Step 1:** `cargo fmt --all -- --check` e `./script/clippy -p sidebar` → nessun avviso.
- [ ] **Step 2:** `cargo test -p sidebar` e `cargo check -p zed` → superati.
- [ ] **Step 3:** avviare Zed compilato su un repository con almeno tre worktree, uno vuoto, e controllare:
  - aspetto in tema chiaro e scuro, a 200 px e a larghezza normale: nome, indicatori e "+" sempre leggibili, si tronca prima il branch;
  - un thread che finisce mentre se ne guarda un altro, anche in un progetto diverso e chiuso;
  - "+" e clic su un worktree vuoto;
  - gruppi chiusi e pallini dopo un riavvio.
- [ ] **Step 4:** correggere i problemi trovati, ognuno con un test se riguarda il comportamento, e fare il commit.
