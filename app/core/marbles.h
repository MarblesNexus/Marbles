// Brücke zum Kern in Rust, siehe src/lib.rs.
#pragma once
#include <stdbool.h>

typedef struct MarblesSession MarblesSession;

/// Öffnet eine Wallet, noch ohne Node. `peers` ist mit Leerzeichen getrennt und darf leer sein.
/// Mit `nur-diese` darin verbindet sich die Wallet mit niemandem sonst, mit `tor` oder
/// `tor=IP:PORT` läuft alles ins Internet über Tor.
/// NULL bei unbekanntem Netz oder wenn der Ordner nicht angelegt werden kann.
MarblesSession *marbles_open(const char *net, const char *dir, const char *peers);

/// Wie marbles_open, aber als leichte Wallet: Sie lädt keine Kette, sondern fragt fremde Nodes
/// und prüft deren Antworten. `sync` gleicht ab, `view` zeigt den letzten Abgleich.
MarblesSession *marbles_open_light(const char *net, const char *dir, const char *peers);

/// Startet die eigene Node als eigenen Prozess: dieses Programm mit `--node-helper`. Dort muss
/// es nur marbles_serve aufrufen. Vor dem ersten marbles_call.
void marbles_use_helper(MarblesSession *session);
void marbles_serve(MarblesSession *session);

/// Muss jede App für den Rechner als Allererstes aufrufen. `true`: Dieser Prozess war nur Tor und
/// ist fertig, das Programm muss enden.
bool marbles_tor_helper(void);

/// Ein Satz, den alle Apps gleich sagen (src/words.rs). NULL bei unbekanntem Namen, sonst mit
/// marbles_free freigeben.
char *marbles_words(const char *name);

/// Netz, in dem eine App ohne weitere Angaben läuft. Nicht freigeben.
const char *marbles_net(void);

/// Ein Text der App in der eingestellten Sprache, Schlüssel ist der deutsche. Lücken bleiben
/// als {} stehen. Mit marbles_free freigeben.
char *marbles_say(const char *text);

/// Stellt die Sprache ein: `de...` ist Deutsch, alles andere Englisch. Liefert 0 oder 1.
int marbles_language(const char *tag);

/// Führt einen Befehl aus und wartet auf die Antwort: '+' und Text oder '-' und Fehler.
/// Die Antwort gehört dem Aufrufer und muss mit marbles_free zurückgegeben werden.
char *marbles_call(MarblesSession *session, const char *line);

/// Überschreibt den Text und gibt ihn frei.
void marbles_free(char *text);

/// Beendet auch die eigene Node. Danach ist `session` ungültig.
void marbles_close(MarblesSession *session);
