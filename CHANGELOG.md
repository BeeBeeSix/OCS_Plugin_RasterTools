# Registro delle modifiche

Tutte le modifiche rilevanti di Raster Tools sono annotate qui.
Formato: [Keep a Changelog](https://keepachangelog.com/it/1.1.0/).
Numerazione: [Semantic Versioning](https://semver.org/lang/it/) —
`0.x.y` indica una versione iniziale, ancora in fase di test.

Le note di ogni release su GitHub vengono prese automaticamente dalla sezione
della versione corrispondente. Scrivi le novità sotto **[Non rilasciato]**:
lo script `scripts/release.ps1` le sposta nella nuova versione al momento
del rilascio.

## [Non rilasciato]

## [0.15.0] - 2026-12-28
### Modificato
- Ricompilato per Open CAD Studio v2026.53 (API plugin 108)

### Aggiunto
- Immagini **ECW** in `RT_ATTACH`, `RT_FOLDER`, `RT_WORLD`, `RT_PATH` e `RT_FIND`: posizione dall'intestazione del file, altrimenti da `.eww` / `.ecww` / `.wld`.
- `RT_TRANSP` non è disponibile per le immagini ECW.

### Modificato
- Compilato per il ramo principale di Open CAD Studio (commit `31302e8c`, API plugin 98): non funziona con la v2026.52.

## [0.14.0] - 2026-12-22
### Modificato
- Ricompilato per Open CAD Studio v2026.52 (API plugin 81)

### Aggiunto
- Supporto **JPEG 2000 (`.jp2`)** in `RT_ATTACH` (selezione file, modo File world), `RT_FOLDER` e `RT_WORLD`:
  dimensione in pixel e georeferenziazione si leggono dall'intestazione del JP2 (box `uuid` **GeoJP2**, oppure
  origine + vettori di passo **GMLJP2**); non serve il `.j2w` (se l'intestazione non ha nulla, un `.j2w` accanto
  al file viene comunque usato).

## [0.13.0] - 2026-12-07
### Modificato
- Ricompilato per Open CAD Studio v2026.49 (API plugin 46)
### Aggiunto
- File PNG con **pixel non quadrati**: quando il blocco `pHYs` indica risoluzioni diverse in x e in y
  (ad esempio 300 × 150 DPI), `RT_ATTACH` (modi a schermo, per larghezza, a DPI e a pixel) inserisce
  l'immagine con le proporzioni reali invece di deformarla come se i pixel fossero quadrati, e riporta la
  risoluzione trovata. I pixel quadrati e le differenze di arrotondamento tra gli assi restano come prima.

## [0.12.1] - 2026-12-03

### Aggiunto
- Ubicazione geografica con **punto di progetto**: quando `GEOGRAPHICLOCATION` collega un punto del disegno
  (punto di progetto) a una posizione reale (punto di riferimento, con eventuale nord ruotato e scala delle
  unità), il posizionamento da file world / GeoTIFF (`RT_ATTACH` modo File world, `RT_FOLDER`, `RT_WORLD`) e le
  mappe base (`RT_OSM`) vengono convertiti nelle coordinate locali del disegno. Prima si usavano le coordinate
  reali così com'erano, e immagini e mappe base finivano lontano dal disegno quando il punto di progetto non
  coincideva con il punto di riferimento. L'area scelta in `RT_OSM` viene convertita in coordinate reali per lo
  scaricamento e la mappa torna sull'area scelta; la finestra mostra coordinate reali.
- `RT_GEO [ON|OFF]`: mostra la corrispondenza attiva e disattiva/riattiva la correzione.
- `RT_GLRP`: imposta l'ubicazione geografica del disegno in una finestra (codice EPSG, coordinate reali Est / Nord
  del punto di progetto, coordinate del punto di progetto nel disegno e angolo del nord facoltativo), o da riga di
  comando (`RT_GLRP 2193 1684395 6100095`).
- `RT_OSM`: tre nuovi tipi di sorgente per le mappe base, scelti dal testo nel campo sorgente: **COG** (Cloud-Optimized
  GeoTIFF, URL o file; richieste di intervallo HTTP, solo le tessere necessarie; TIFF/BigTIFF, WebP / JPEG / LZW /
  Deflate, overview, riproiezione nel sistema del disegno) con risoluzione **STAC** per scegliere un rilievo LINZ per
  parola chiave (`auckland 0.075m`) (preset *LINZ New Zealand aerial imagery*, EPSG:2193, CC BY 4.0); **PMTiles** v3 (URL o
  file, gzip, raster o vettoriale; preset *Protomaps basemap*); **MBTiles** (file locale, raster o vettoriale OpenMapTiles).
  Le tessere vettoriali sono disegnate con uno stile fisso (senza etichette) e restano nitide oltre l'ultimo livello.
- Nuovo gruppo **Ubicazione** nella barra (`RT_GLRP`, `RT_GEO`). I comandi dei plugin compaiono nel completamento
  automatico dalla barra, quindi `RT_GEO` / `RT_GLRP` ora si trovano.
  
## [0.12.0] - 2026-11-30
### Modificato
- Ricompilato per Open CAD Studio v2026.48 (API plugin 33)

## [0.11.0] - 2026-11-23
### Modificato
- Ricompilato per Open CAD Studio v2026.47 (API plugin 28)

## [0.10.3] - 2026-11-16

### Aggiunto
- `RT_OSM`: se il disegno ha una posizione geografica (comando `GEOGRAPHICLOCATION`, oggetto GEODATA),
  il codice EPSG viene letto da lì e inserito nel campo EPSG della finestra (ha la precedenza
  sull'ultimo codice usato). Se non c'è posizione geografica, resta l'ultimo codice usato.

### Modificato
- Ricompilato per Open CAD Studio v2026.46 (API plugin 23): corregge l'errore di caricamento
  «plugin reads codec types of wire schema …, but the host writes …».

## [0.10.2] - 2026-11-14

### Aggiunto
- `RT_OSM` senza selezione: chiede l'angolo in basso a sinistra e quello in alto a destra
  (rettangolo e dimensioni in tempo reale); nella finestra la casella «Scegli di nuovo i due angoli» li richiede.
- Elenco a discesa delle sorgenti: OpenStreetMap, Esri World Imagery, USGS Imagery, Altro (URL).
- Casella «Mostra le condizioni d'uso di Esri» (testo nella riga di comando).
- Esri World Imagery: MTEXT con data, risoluzione, precisione e fornitore delle immagini
  (livello 4 «Citations» del servizio), accanto all'immagine. Per Esri non si tiene la cache delle tessere.

### Corretto
- `RT_OSM`: dopo il secondo angolo il comando veniva annullato («Command cancelled»): l'Invio
  aggiunto dal CAD alla riga a più parole chiudeva subito la finestra. Ora gli argomenti passano
  dal meccanismo «deferred» (anche per «Scegli di nuovo» e «Mostra le condizioni»).

## [0.10.1] - 2026-11-14

### Corretto
- `RT_OSM`: la cache delle tessere viene decodificata dal contenuto, quindi tessere JPEG/WebP
  (tipiche delle ortofoto) funzionano anche se salvate con estensione .png.
- `RT_OSM`: con un URL diverso da OpenStreetMap il livello è `BASEMAP`, il file si chiama
  `map_epsg…` e il testo di credito è "Map tiles: <host>" invece di "© OpenStreetMap contributors".

## [0.10.0] - 2026-11-13

### Aggiunto
- **Mappa base** (`RT_OSM`, scheda Inserisci): si seleziona un rettangolo (polilinea chiusa),
  si indica il codice EPSG del disegno (UTM, NZTM, ecc.) e il plugin scarica le tessere
  OpenStreetMap, le riproietta in un raster orientato a nord nel sistema del disegno e lo
  inserisce (PNG + file world accanto al disegno, layer `OSM`, dietro al disegno) con il
  credito "© OpenStreetMap contributors". Dimensione pixel automatica o scelta, tetto di
  tessere (64 di default), sorgente tessere configurabile, cache di 7 giorni.
  Forma rapida: `RT_OSM <EPSG> [pixel] [max-tessere]`.

## [0.9.4] - 2026-11-13

### Aggiunto
- **Attiva alfa** (`RT_ALPHAON`, scheda Trasparenza): attiva il flag di trasparenza sulle
  immagini selezionate, o su tutte quelle del disegno se non c'è selezione, così il canale
  alfa dei PNG/TIFF a 32 bit viene usato. Cambia solo il flag: nessun file viene scritto
  o copiato. `RT_TRANSPOFF` lo disattiva.

## [0.9.3] - 2026-11-13

### Modificato
- Le immagini inserite con `RT_ATTACH` e `RT_FOLDER` hanno ora la **trasparenza
  attiva**: il canale alfa di PNG/TIFF a 32 bit viene rispettato a schermo e nelle
  stampe/PDF (prima le aree trasparenti venivano disegnate opache, di solito nere).
  Per le immagini già nel disegno vale `RT_TRANSP`; `RT_TRANSPOFF` la disattiva.

## [0.9.2] - 2026-11-13

### Aggiunto
- **GeoTIFF**: per i file `.tif`/`.tiff` la georeferenziazione viene letta dai tag
  nell'intestazione del file (scala pixel + punto di aggancio, oppure matrice di
  trasformazione; TIFF classico e BigTIFF; PixelIsArea/PixelIsPoint). Vale per
  *File world* in `RT_ATTACH`, `RT_WORLD` e `RT_FOLDER`. Il `.tfw` accanto serve solo
  se il TIFF non ha tag geografici. Più punti di controllo (GCP) non sono supportati.

## [0.9.1] - 2026-11-13

### Aggiunto
- **Inserisci cartella** (`RT_FOLDER`, scheda Inserisci): si sceglie un'immagine
  qualsiasi della cartella e vengono inserite tutte le immagini di quella cartella,
  ognuna dove dice il suo file world, sul layer RASTER (creato se manca), dietro al
  disegno; poi zoom estensione. Le immagini senza file world e quelle già nel disegno
  vengono saltate e segnalate. Un solo passo di annullamento.

## [0.9.0] - 2026-11-13

### Aggiunto
- **File world** (`.pgw`, `.tfw`, `.jgw`, `.gfw`, `.bpw`, `.wld`): in **Inserisci
  immagine** (`RT_ATTACH`) nuovo modo di dimensione *File world*: l'immagine va
  subito dove dice il file accanto (posizione, scala ed eventuale rotazione), sul
  layer scelto, senza clic. Il file si cerca nella stessa cartella con lo stesso
  nome (maiuscole/minuscole ininfluenti).
- **Da file world** (`RT_WORLD`, scheda Posizione): rimette al loro posto le immagini
  già nel disegno (selezionate, o cliccate) leggendo il file world; i ritagli restano.

## [0.8.0] - 2026-11-11

### Aggiunto
- **Allinea 2 punti** (`RT_ALIGN`): georeferenzia un'immagine. Si clicca un punto
  riconoscibile sull'immagine e dove deve andare, poi un secondo punto e la sua
  destinazione: l'immagine si sposta, ruota e scala da sola. Invio dopo la prima
  coppia = solo spostamento.
- **Ruota** (`RT_ROTATE`): con il mouse (centro, punto di riferimento, nuova
  direzione: allinea a una linea) oppure di un angolo esatto (Invio).
- **Inserire un PDF** (`RT_ATTACH`): da un PDF, per esempio un estratto di mappa
  catastale, il plugin ricava l'immagine contenuta alla sua risoluzione e la salva
  come `<nome>_pdf.png`. Nuovo campo **Scala della mappa 1:** per il modo DPI: un
  estratto a 300 DPI in scala 1:2000 entra nelle sue dimensioni reali in metri.
- **Porta dietro** (`RT_BACK`): le immagini vanno dietro alle linee del disegno; le
  immagini inserite con `RT_ATTACH` ci vanno da sole.
- **Pulisci copie** (`RT_PURGE`): sposta in una sottocartella `_trasp-non-usate` le
  copie trasparenti che nessuna immagine del disegno usa più.
- **Guida** (`RT_GUIDE`): pulsante con una breve guida a tutti i comandi.

### Modificato
- Il registro diagnostico ora è **spento di serie**: `RT_DIAG ON` / `RT_DIAG OFF`.
  *Two-point georeferencing, rotation, PDF map import with map scale, send behind,
  clean-up of unused transparent copies, in-app guide; diagnostic log off by
  default (`RT_DIAG ON`).*

## [0.7.0] - 2026-11-09

### Aggiunto
- **Colorare la mappa con il colore del layer** (`RT_TRANSP`). Nella finestra
  "Colore trasparente" c'è la nuova opzione *Colora il resto con il colore del
  layer*: lo sfondo sparisce e tutto il resto prende il colore del layer
  dell'immagine, con i bordi sfumati. Le linee nere di una mappa catastale
  diventano per esempio bianche e ben leggibili sullo sfondo scuro, senza l'alone
  chiaro e le linee "sgranate" che lasciava la sola trasparenza. È attiva di serie
  quando il colore scelto è chiaro (la carta di una scansione).
- **Layer dell'immagine inserita** (`RT_ATTACH`). La finestra di inserimento chiede
  il layer: viene proposto **RASTER**, creato (bianco) se nel disegno non esiste,
  oppure un altro layer a scelta.
  *Colour a scanned map with its layer's colour (soft edges, readable on the dark
  background); `RT_ATTACH` asks for the layer, RASTER by default.*

## [0.6.2] - 2026-11-08

### Aggiunto
- Registro diagnostico `rastertools-log.txt` nella cartella delle impostazioni di
  Open CAD Studio: i comandi ricevuti dal plugin e i passaggi di `RT_TRANSP`, per
  capire dove si ferma un comando quando la riga di comando non mostra nulla.
  *Diagnostic log `rastertools-log.txt` in Open CAD Studio's settings folder.*

## [0.6.1] - 2026-11-08

### Corretto
- **Il pulsante "Rendi trasparente" non faceva nulla.** La finestra si apriva, ma
  il CAD la chiudeva subito "dietro le quinte" e il pulsante restava senza effetto.
  Lo stesso difetto poteva bloccare anche altri passaggi aperti dopo aver scelto
  l'immagine: "Inserisci immagine" (scelta del punto) e "Dimensioni / DPI" o
  "Cambia percorso" senza immagine selezionata prima.
  *Fixed: the "Make transparent" button did nothing; the same flaw could also
  stop "Insert image" placement and the Size / Change path dialogs opened after
  picking an image.*

## [0.6.0] - 2026-11-08

### Modificato
- **Compatibile con Open CAD Studio 2026.45** (Plugin API 16). La 2026.45 rifiuta
  i plugin compilati per la versione precedente (all'avvio dava errore sui
  plugin). Questa versione funziona **solo con la 2026.45**: chi usa ancora la
  2026.44 resti alla 0.5.1.
  *Built for Open CAD Studio 2026.45 (API 16); for 2026.44 stay on 0.5.1.*

## [0.5.1] - 2026-11-08

### Corretto
- **Colore trasparente su scansioni grandi.** Con immagini molto grandi (per esempio
  una mappa catastale da 7000 × 10000 pixel) il comando si interrompeva senza
  messaggi: salvare la copia PNG richiedeva più dei 30 secondi che Open CAD Studio
  concede a un comando del plugin. Ora il salvataggio è molto più veloce, il plugin
  tiene informato il CAD mentre lavora e mostra un messaggio "attendere…" per le
  immagini grandi; usa anche meno memoria.
- Se la stessa immagine è inserita più volte nel disegno (copie sovrapposte),
  `RT_TRANSP` ricollega alla copia trasparente tutte le copie dello stesso file:
  prima una copia ancora opaca poteva coprire quella resa trasparente.
  *Transparent colour now works on large scans (fast PNG saving, no 30-second
  timeout) and on images inserted several times.*

## [0.5.0] - 2026-11-08

### Aggiunto
- **Colore trasparente** (`RT_TRANSP`, scheda Raster › Trasparenza): si sceglie
  l'immagine, poi si clicca **direttamente sull'immagine** il colore da rendere
  trasparente (per esempio lo sfondo bianco di una scansione). Una finestra mostra
  il colore scelto e chiede la **tolleranza** (per i colori simili; 10% proposto per
  JPG, 2% per gli altri formati) e se agire su tutta l'immagine o **solo sull'area
  collegata al punto cliccato**. Il plugin salva una copia PNG con la trasparenza
  accanto all'originale (`<nome>_trasp-N.png`, l'originale non viene toccato),
  ricollega l'immagine alla copia e attiva la trasparenza. Il comando si può
  ripetere per togliere altri colori.
- `RT_TRANSPOFF` (Togli trasparenza): spegne la trasparenza delle immagini.
  *Transparent colour: `RT_TRANSP` picks an image, then the colour to drop with a
  click on the image (tolerance, whole image or connected area only); a PNG copy
  is saved next to the original. `RT_TRANSPOFF` turns transparency off.*

## [0.4.0] - 2026-11-05

### Aggiunto
- **Inglese e italiano.** Il plugin parla inglese, oppure italiano quando Open CAD
  Studio è in italiano (con l'impostazione "Sistema", quando Windows è in italiano).
  Messaggi, richieste, finestre ed etichette della barra seguono la lingua; il nuovo
  comando `RT_LANG IT|EN|AUTO` la forza a mano.
  *English and Italian: the plugin follows Open CAD Studio's language (English by
  default); `RT_LANG IT|EN|AUTO` forces one.*
- README e riferimento dei comandi in inglese (`README.md`, `PLUGIN.md`) e in
  italiano (`README.it.md`, `PLUGIN.it.md`), con l'avvertenza "progetto amatoriale".

## [0.3.1] - 2026-11-05

### Corretto
- La compilazione su GitHub non riusciva più: la libreria DWG `acadrust`, da cui
  dipende Open CAD Studio, è stata spostata in un altro repository. Il plugin ora la
  scarica dal nuovo indirizzo (stessa versione, nessun cambiamento di funzioni).
  Questa versione pubblica anche l'inserimento di immagini della 0.3.0.

## [0.3.0] - 2026-11-05

### Aggiunto
- **Inserimento di immagini** nel disegno (`RT_ATTACH`, pulsante *Inserisci immagine*):
  si sceglie il file (GIF, JPG, PNG, BMP, TIFF, WebP) e la dimensione — indicata a
  schermo con due punti (proporzionale), per larghezza, per risoluzione DPI oppure
  1 pixel = 1 unità — poi si clicca il punto di inserimento. L'immagine va sul layer
  corrente e il file resta collegato; l'unità per i DPI è proposta in base alle
  unità del disegno.

## [0.2.0] - 2026-11-04

### Aggiunto
- Ritaglio, foro e separazione con un **poligono** disegnato a clic (`RT_CLIPPOLY`,
  `RT_HOLEPOLY`, `RT_CUTPOLY`): Invio o un clic sul primo vertice chiudono il poligono.
- Ritaglio, foro e separazione con una **polilinea chiusa**, un cerchio o un'ellisse
  già presenti nel disegno (`RT_CLIPPL`, `RT_HOLEPL`, `RT_CUTPL`); i lati ad arco
  delle polilinee sono seguiti fedelmente. Si sceglie la polilinea cliccandola o
  cliccando al suo interno; se immagine e polilinea sono già selezionate il ritaglio
  è immediato.
- Nella scheda Raster i pulsanti Ritaglia, Foro e Separa pezzo diventano menu con
  tre scelte: Rettangolo, Poligono, Da polilinea.

### Modificato
- Un nuovo ritaglio su un'immagine già ritagliata restringe il ritaglio anche con i
  poligoni (se entrambi i contorni sono concavi, il nuovo sostituisce il vecchio).
- I contorni che si intersecano con se stessi vengono rifiutati con un messaggio chiaro.

## [0.1.0] - 2026-11-04

Prima versione pubblica, in fase di test.

### Aggiunto
- Ritaglio rettangolare che tiene l'interno (`RT_CLIP`); ripetuto, restringe il ritaglio.
- Foro rettangolare che nasconde l'interno (`RT_CLIPHOLE`).
- Separazione di un pezzo in una nuova immagine spostabile (`RT_CUT`).
- Rimozione del ritaglio (`RT_UNCLIP`).
- Ridimensionamento proporzionale trascinando un angolo (`RT_RESIZE`).
- Ridimensionamento per larghezza, altezza, fattore di scala o risoluzione DPI (`RT_SIZE`).
- Cambio del file su disco, mantenendo la larghezza nel disegno (`RT_PATH`).
- Ricerca in una cartella dei file spostati (`RT_FIND`).
- Elenco delle immagini con percorso, pixel, dimensioni e stato del file (`RT_LIST`).
- Formati: GIF, JPG, PNG, BMP, TIFF, WebP.
- Compatibile con Open CAD Studio v2026.44 (Plugin API 14).

