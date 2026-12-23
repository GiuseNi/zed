# Suggerimento del prossimo messaggio

**Scopo:** a fine turno mostrare nel campo vuoto della chat il messaggio che l'utente probabilmente
invierà, accettabile con Tab. Non parte mai da solo.

**Approcci:** (scelto) usare i suggerimenti dell'agente, aggiornamento ACP `prompt_suggestions_update`,
già supportato da `claude-agent-acp`; (scartato) generarli in Zed con un secondo modello, che coprirebbe
lo Zed Agent ma richiede un modello, un prompt e l'invio della conversazione altrove.

**Comportamento**
- Zed dichiara `session.promptSuggestions` (v1 e v2) se `agent.prompt_suggestions` è attivo (default).
- `AcpThread` conserva il primo suggerimento fatto solo di testo e link; quelli vuoti sono ignorati.
- È scartato a ogni invio, quando l'agente riprende a lavorare e quando la conversazione è riavvolta.
- `MessageEditor` lo mostra come segnaposto; ricompare se il campo viene svuotato.
- Tab lo inserisce come testo modificabile (`agent::AcceptPromptSuggestion`), anche in modalità Vim.
- Spegnere l'impostazione lo nasconde subito; l'agente smette di generarlo alla connessione successiva.

**Fuori ambito:** Zed Agent integrato, elenco di più suggerimenti, invio automatico.

**Verifica:** test in `acp_thread` (ciclo di vita), `agent_servers` (capacità e v2), `agent_ui`
(segnaposto, Tab, testo già scritto, impostazione spenta).
