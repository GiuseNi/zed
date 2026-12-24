# Barra laterale: thread raggruppati per worktree

Stato: approvato il 24 dicembre 2026

## Perché

Mentre lavoro in un thread non mi accorgo che un altro ha finito o ha bisogno di me.
Inoltre i thread di worktree diversi sono mescolati sotto lo stesso progetto.

## Cosa voglio

- I worktree raggruppati per progetto, in sottogruppi richiudibili.
- Tutti i worktree del progetto, anche quelli senza thread.
- Per ogni worktree, il branch su cui si trova ora.
- Per ogni worktree, se un thread ha bisogno di me, ha avuto un errore, ha finito o è in esecuzione.

## Cosa non voglio

- Thread divisi solo da una riga.
- Thread che finiscono senza che la barra laterale me lo segnali, anche dopo un riavvio.

## Fuori dal progetto

- Notifiche di sistema e suoni: restano come sono.
- Salvare il branch su cui è nato un thread.

## Approcci considerati

1. **Sottogruppi richiudibili (scelto).** Gruppi ben separati, e si chiude ciò che non serve.
   Richiede di adattare tastiera, ricerca e salvataggio dello stato.
2. **Elenco con separatori.** Modifica più piccola, ma i gruppi non si chiudono e l'elenco si allunga.
   Scartato: è proprio la divisione "solo da una riga".

## Aspetto

```
zed
  ▾ Cartella principale  ⟳            ⎇ build-unica
      Thread A                               ora
      Thread B                               2 h
  ▸ remote-control-4eb3f1 (3)  ⚠ 1  ● 2   ⎇ claude/remote-…
  ▸ suggerimento-messaggio (2)        nessun branch
    prova-tema                    +   ⎇ prova-tema
sito-web
    Thread D                                 4 g
```

Il nome del progetto è il più grande e in grassetto. Worktree e thread hanno la stessa dimensione,
con il worktree più marcato. I thread sono rientrati, con l'icona allineata al nome del worktree.

## Comportamento

### Gruppi

- L'intestazione del worktree compare se il progetto ha almeno due worktree, con o senza thread.
  Altrimenti il progetto resta com'è oggi.
- I worktree senza thread né terminali stanno in fondo, in ordine alfabetico e con testo attenuato.
  Non hanno la freccia, perché non c'è nulla da aprire.
- I worktree si vedono anche se il progetto non è aperto nella finestra: worktree e branch si leggono da Git
  e si aggiornano quando si torna sulla finestra di Zed.
  Nei progetti remoti non aperti compaiono solo i worktree che hanno thread.
- I thread di un worktree rimosso restano sotto il progetto da cui viene, con la scritta "rimosso" e senza "+".
  Vale per una cartella senza repository Git, se un thread salvato la collega al progetto
  o se sta dove Zed crea i worktree del progetto. Senza questi indizi resta un progetto a sé.
- Anche i terminali vengono raggruppati, insieme ai thread.
- La cartella principale è sempre in cima, anche se vuota. Gli altri worktree con thread seguono per attività più recente.
  Dentro ogni gruppo l'ordine resta quello attuale.
- Sotto un'intestazione di worktree, le righe non ripetono worktree e branch.
- Un gruppo chiuso mostra quanti elementi contiene.
- I gruppi chiusi restano chiusi dopo il riavvio. I gruppi nuovi nascono aperti.

### Creare un thread

- Il "+" su un worktree crea subito un thread lì, senza menu. Compare al passaggio del mouse,
  come quello del progetto. Nei worktree vuoti è sempre visibile.
- Su un worktree vuoto, anche un clic sulla riga o Invio fa lo stesso.
- Come oggi, la finestra passa a quel worktree e il cursore va nel campo del messaggio.
  Se il worktree non è ancora aperto, Zed prima lo apre.
- Se il gruppo era chiuso, si apre per mostrare il nuovo thread.
- Come il "+" attuale, crea un thread o un terminale a seconda dell'ultimo tipo usato.
- Il "+" sul progetto non cambia: apre il menu per scegliere un worktree già aperto o crearne uno nuovo.
- Se l'apertura non riesce, un messaggio spiega il motivo.

### Archiviare un worktree

- "Archivia worktree…" sta nel menu "…" del worktree, che si apre anche con il tasto destro.
  Vale anche per i worktree creati fuori da Zed. Non c'è un comando per eliminare.
- La conferma indica cartella, branch, numero di thread ed elenco dei file ignorati da Git, che andranno persi.
- Zed salva in Git le modifiche non ancora in un commit, compresi i file nuovi. Poi archivia i thread e rimuove la cartella.
  Branch e commit restano. Se il salvataggio non riesce, thread e cartella restano dove sono.
- Se la cartella non si riesce a rimuovere, il salvataggio resta.
- Per ripristinare tutto si riapre un suo thread dalla cronologia.
- Non si può archiviare, e un messaggio spiega perché, se nel worktree c'è un thread in esecuzione o in attesa,
  un terminale, una bozza, un file non salvato o un altro repository; se è aperto in un'altra finestra;
  se un thread lo usa insieme ad altre cartelle; se non ha thread da cui ripristinarlo.
- La voce manca sulla cartella principale e sui worktree con più cartelle.
- Per un worktree già rimosso si archiviano solo i thread.

### Branch

- È quello attivo ora nel worktree e si aggiorna quando cambia.
- Se il worktree non ha un branch attivo: "nessun branch".
- Se Zed non può saperlo, per esempio perché la cartella non esiste più, non mostra nulla.
- I nomi lunghi vengono troncati, con nome e percorso completi al passaggio del mouse.

### Indicatori

| Stato | Indicatore | Quando sparisce |
|---|---|---|
| Ha bisogno di me | triangolo di avviso con numero | quando rispondo |
| Errore | icona rossa con numero | quando il thread esce dall'errore |
| Finito e non ancora visto | pallino colorato con numero | quando apro il thread |
| In esecuzione | rotellina | quando il thread si ferma |

- Sul worktree sono sempre visibili, a gruppo aperto o chiuso.
- Se ci sono più stati, si vedono tutti: nessuno ne nasconde un altro.
- L'intestazione del progetto riassume gli stessi stati quando il progetto è chiuso
  o quando resta fissata in alto durante lo scorrimento.
- Ogni indicatore ha un suggerimento che ne spiega il significato.
- I pallini "finito" non ancora visti vengono salvati e tornano dopo il riavvio.
  Quelli di thread eliminati o archiviati vengono scartati.

### Tastiera e ricerca

- Le frecce passano anche sulle intestazioni dei worktree. Invio le apre e le chiude, tranne quelle dei worktree vuoti.
- Destra apre il gruppo. Sinistra chiude il worktree dal thread selezionato, poi il progetto.
- "Chiudi tutto" e "Apri tutto" valgono anche per i worktree.
- La ricerca trova anche il nome del branch, compresi i worktree vuoti. Mostra i risultati anche nei gruppi chiusi, senza riaprirli.

## Vincoli

- Il lavoro resta in `crates/sidebar`, soprattutto in `sidebar.rs`, tranne il rientro delle righe in `ThreadItem` (`crates/ui`) e il piano di archiviazione in `crates/agent_ui`. I nuovi testi sono in italiano, come nel resto del fork.
- Un worktree è identificato dalle cartelle del thread, così funzionano anche i progetti con più cartelle.
- Gli stati vanno calcolati anche per i gruppi chiusi, i cui thread oggi non vengono caricati quando è chiuso il progetto.
- Prima di modificare il codice va applicata la regola di `AGENTS.md` sull'avviso in `README.md`.

## Verifica

Test automatici in `sidebar_tests.rs`:

- un solo worktree e più worktree;
- worktree vuoti: posizione, comparsa e rimozione;
- progetto non aperto: worktree, branch e aggiornamento al ritorno sulla finestra;
- worktree rimossi riuniti sotto il progetto, anche quando sono aperti, e cartelle estranee lasciate dove sono;
- creazione di un thread in un worktree aperto, non ancora aperto e che non si riesce ad aprire;
- archiviazione: conferma e annullamento, ripristino, motivi che la impediscono, worktree già rimosso;
- pallini "finito" ripristinati dopo il riavvio e scartati se il thread non c'è più;
- ordine dei gruppi;
- cambio di branch;
- apertura, chiusura e ripristino dopo il riavvio;
- ogni indicatore, più stati insieme, progetto chiuso;
- un thread che finisce mentre ne sto guardando un altro;
- tastiera e ricerca.

Infine, una prova nell'app compilata.

## Scelte lasciate a chi sviluppa

Icone, colori e spaziature esatte, seguendo il tema e i componenti già usati nella barra laterale.
