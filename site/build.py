#!/usr/bin/env python3
"""Makes the site, in English and in Italian: python3 site/build.py <address> <folder>"""
import json
import shutil
import sys
from html import escape
from math import cos, pi, sin
from pathlib import Path
from re import sub

HERE = Path(__file__).parent
ROOT = sys.argv[1].rstrip("/") + "/"
OUT = Path(sys.argv[2])
REPO = "https://github.com/DebugSultan/tyrewarmer"
DOCS = REPO + "/blob/prototipo/docs/"
SETUP = REPO + "/releases/latest/download/TyreWarmer-Setup.exe"
GIVE = "https://www.paypal.com/donate/?hosted_button_id=QXCBJ2ZUNCBQG"
# Seconds: the hard drive alone, and from the second time on. The conditions are in docs/measurements.md.
F1, BEAM = (41.6, 16.5), (86.7, 52.8)

EN = dict(
    lang="en", path="", other=("it/", "Italiano", "it"),
    title="TyreWarmer: a free, open source SSD cache for hard drives on Windows 11",
    description="Makes games on a slow hard drive load like from an SSD, with a small SSD as a cache. Free and open source, for Windows 11, with no kernel driver of its own.",
    guide="Guide", code="Code", h1="Keep the library<br>on a hard drive.<br>Play it from an SSD.",
    lead="TyreWarmer makes a small SSD work as a cache for a big hard drive. What you play ends up on the SSD by itself: nothing to move, nothing to reinstall.",
    get="Download for Windows 11", under="Free and open source. Not signed yet: <a href='#before'>what Windows will say</a>.",
    f1="Loading a track in F1 24, in real time", beam="From the desktop to the car in BeamNG.drive, in real time",
    alone="Hard drive alone", warm="With TyreWarmer", loading="Loading", ready="Ready to drive", tyre="{} seconds",
    note="Measured on a PC with a 7200 rpm hard drive and a cheap 256 GB SATA SSD, from the second time the game is loaded. The first time is as slow as ever: that is when the tyre gets warm.",
    how=[("It learns what you play", "The first time, a game comes from the hard drive as always, and what is read is copied to the SSD on its way. The next time it comes from there. It works on blocks, below the files: of a 100 GB game, only the parts that are really read take room."),
         ("Your files stay where they are", "The SSD only holds copies. If it dies, the hard drive goes on alone with everything on it. Take TyreWarmer away, and you have the same plain disk as before."),
         ("New games install quicker, if you want", "With fast writes on, what you install goes to the SSD first and moves to the hard drive in the background. They are off at the start: if the SSD died in that moment, the last writes would be lost.")],
    window="The window of TyreWarmer: a tyre shows that 69% of what was read came from the SSD, and below it are the room taken by the cache and the switch for fast writes.",
    numbers="What we measured", numbers_text="One gaming PC, a Ryzen 5 2600 with 16 GB of memory. The memory of Windows is emptied before each run, so nothing comes from there. <a href='{docs}measurements.md'>All the numbers</a>, with those that did not go well.",
    heads=("", "Hard drive alone", "First time with TyreWarmer", "From the second time on"),
    rows=(("F1 24, loading a track", 41.6, 42.8, 16.5), ("BeamNG.drive, from the desktop to the car", 86.7, 89.7, 52.8), ("Assetto Corsa, reading 890 of its files", 23.1, 14.5, 5.2), ("Euro Truck Simulator 2, reading 16 of its files", 19.4, 9.9, 4.4)),
    sizes="How much SSD it takes", sizes_text="A part of the SSD you already have is enough to begin. These sizes come from <a href='{docs}sizes.md'>a simulation</a> of 240 evenings of play.",
    size_heads=("Hard drive", "At least", "Best", "More is wasted"), size_rows=(("Up to 500 GB", "32 GB", "64 GB", "128 GB"), ("1 TB and more", "64 GB", "256 GB", "512 GB")),
    questions="Questions",
    faq=[("Can I use a small SSD as a cache for a hard drive on Windows 11?", "Yes, this is what TyreWarmer does. You choose the hard drive, the SSD, and how much of it to use. It needs no special motherboard, processor or brand of SSD."),
         ("Do I have to move or reinstall my games?", "No. Letters, folders and launchers stay as they are. Steam and the others do not know that it is there."),
         ("Is it like moving a game to the SSD?", "It is less work, and takes less room: only the parts that are read are copied, for all your games together, and what you stop using leaves room by itself. A game that is all on a good SSD is still quicker."),
         ("What happens if I remove it?", "It goes away from Settings > Apps, like any other program. The hard drive goes back to Windows as it was, with all its files."),
         ("Does it work on Windows 10, or with the drive Windows starts from?", "No. It is made for Windows 11, and for a hard drive that is not the one Windows starts from."),
         ("Does it send anything?", "Not unless you want. There are anonymous reports that help to improve it: they are off until you turn them on, and you see <a href='{docs}guide.md#anonymous-reports'>exactly what is sent</a> before.")],
    versus="Is it an alternative to PrimoCache?",
    versus_text="Yes, if what you want is an SSD that makes a hard drive quicker on Windows 11, for free and with the code in the open. PrimoCache has been around for years and does more: it also caches in memory, and works on older versions of Windows. We have not measured one against the other.",
    versus_rows=(("Price", "Free", "From $29.95 for one PC, after a trial of 30 days"), ("Licence", "Open source, MIT", "Commercial"), ("Cache on an SSD, kept after a restart", "Yes", "Yes"), ("Cache in memory", "No, Windows does its own", "Yes"),
                 ("Writes that go to the cache first", "To the SSD, off at the start", "To memory or SSD, if you choose it"), ("Windows", "11", "11, 10 and older, and Server"), ("How it gets in", "The iSCSI client of Windows, no kernel driver of its own", "A filter driver in the kernel"), ("Age", "New, tested on few computers", "Years of versions")),
    versus_note="From <a href='https://www.romexsoftware.com/en-us/primo-cache/'>the site of PrimoCache</a>, in December 2026. PrimoCache is a product of Romex Software, that has nothing to do with this project.",
    before="Before you try it",
    before_list=["<b>Keep a copy of the data you do not want to lose.</b> TyreWarmer is tested hard, but on few computers.", "<b>It is not signed yet.</b> Windows says that it does not know who made it: choose More info, then Run anyway. Smart App Control blocks it, and has to be off.", "<b>Online matches with an anti-cheat have not been tried.</b> The one of EA lets you play F1 24 alone."],
    help="Did you try it? <a href='{repo}/blob/prototipo/CONTRIBUTING.md'>Your numbers</a>, good or bad, are the most useful thing you can give.",
    links=(("Code", REPO), ("Guide", DOCS + "guide.md"), ("Measurements", DOCS + "measurements.md"), ("Report a problem", REPO + "/issues/new?template=bug.yml"), ("Feed the laser chicken", GIVE)),
    foot="MIT licence. This page has no cookies and no trackers.",
)
IT = dict(
    lang="it", path="it/", other=("", "English", "en"),
    title="TyreWarmer: cache SSD gratuita e open source per hard disk, su Windows 11",
    description="Fa caricare i giochi su un hard disk lento come da un SSD, usando un piccolo SSD come cache. Gratuito e open source, per Windows 11, senza un proprio driver nel kernel.",
    guide="Guida", code="Codice", h1="Tieni i giochi<br>sull'hard disk,<br>giocali dall'SSD.",
    lead="TyreWarmer usa un piccolo SSD come cache per un grande hard disk. Quello che giochi finisce sull'SSD da solo: niente da spostare, niente da reinstallare.",
    get="Scarica per Windows 11", under="Gratuito e open source. Non è ancora firmato: <a href='#before'>cosa dirà Windows</a>.",
    f1="Caricare una pista di F1 24, in tempo reale", beam="Dal desktop all'auto in BeamNG.drive, in tempo reale",
    alone="Solo l'hard disk", warm="Con TyreWarmer", loading="Sta caricando", ready="Pronti a guidare", tyre="{} secondi",
    note="Misurato su un PC con un hard disk da 7200 giri e un SSD SATA economico da 256 GB, dalla seconda volta che si carica il gioco. La prima è lenta come sempre: è lì che la gomma si scalda.",
    how=[("Impara a cosa giochi", "La prima volta un gioco arriva dall'hard disk come sempre, e quello che viene letto si copia sull'SSD strada facendo. La volta dopo arriva da lì. Lavora a blocchi, sotto i file: di un gioco da 100 GB occupano spazio solo le parti lette davvero."),
         ("I tuoi file restano dove sono", "Sull'SSD ci sono solo copie. Se si rompe, l'hard disk va avanti da solo con tutto quello che contiene. Togli TyreWarmer, e hai lo stesso disco di prima."),
         ("I giochi nuovi si installano prima, se vuoi", "Con le scritture veloci accese, quello che installi va prima sull'SSD e passa all'hard disk in sottofondo. Di partenza sono spente: se l'SSD si rompesse in quel momento, le ultime scritture andrebbero perse.")],
    window="La finestra di TyreWarmer: una gomma mostra che il 69% di ciò che è stato letto è arrivato dall'SSD, e sotto ci sono lo spazio occupato dalla cache e l'interruttore delle scritture veloci.",
    numbers="Cosa abbiamo misurato", numbers_text="Un solo PC da gioco, un Ryzen 5 2600 con 16 GB di memoria. Prima di ogni prova la memoria di Windows viene svuotata, quindi da lì non arriva nulla. <a href='{docs}measurements.md'>Tutti i numeri</a>, compresi quelli andati meno bene, sono in inglese.",
    heads=("", "Solo l'hard disk", "La prima volta con TyreWarmer", "Dalla seconda volta"),
    rows=(("F1 24, caricare una pista", 41.6, 42.8, 16.5), ("BeamNG.drive, dal desktop all'auto", 86.7, 89.7, 52.8), ("Assetto Corsa, leggere 890 dei suoi file", 23.1, 14.5, 5.2), ("Euro Truck Simulator 2, leggere 16 dei suoi file", 19.4, 9.9, 4.4)),
    sizes="Quanto SSD serve", sizes_text="Per cominciare basta una parte dell'SSD che hai già. Queste misure vengono da <a href='{docs}sizes.md'>una simulazione</a> di 240 serate di gioco.",
    size_heads=("Hard disk", "Almeno", "L'ideale", "Oltre è sprecato"), size_rows=(("Fino a 500 GB", "32 GB", "64 GB", "128 GB"), ("Da 1 TB in su", "64 GB", "256 GB", "512 GB")),
    questions="Domande",
    faq=[("Posso usare un piccolo SSD come cache per un hard disk su Windows 11?", "Sì, è quello che fa TyreWarmer. Scegli l'hard disk, l'SSD e quanto usarne. Non servono una scheda madre, un processore o una marca di SSD particolari."),
         ("Devo spostare o reinstallare i giochi?", "No. Lettere, cartelle e launcher restano come sono. Steam e gli altri non sanno nemmeno che c'è."),
         ("È come spostare un gioco sull'SSD?", "È meno lavoro e occupa meno spazio: si copiano solo le parti lette, per tutti i giochi insieme, e quello che non usi più lascia il posto da solo. Un gioco che sta tutto su un buon SSD resta più veloce."),
         ("Cosa succede se lo tolgo?", "Si rimuove da Impostazioni > App, come qualsiasi programma. L'hard disk torna a Windows com'era, con tutti i suoi file."),
         ("Funziona su Windows 10, o con il disco da cui parte Windows?", "No. È fatto per Windows 11 e per un hard disk diverso da quello da cui parte Windows."),
         ("Invia qualcosa?", "Solo se lo vuoi tu. Ci sono segnalazioni anonime che aiutano a migliorarlo: sono spente finché non le accendi, e prima vedi <a href='{docs}guide.md#anonymous-reports'>esattamente cosa parte</a>.")],
    versus="È un'alternativa a PrimoCache?",
    versus_text="Sì, se quello che cerchi è un SSD che renda più veloce un hard disk su Windows 11, gratis e con il codice aperto. PrimoCache esiste da anni e fa di più: usa come cache anche la memoria, e funziona sulle versioni precedenti di Windows. Non li abbiamo misurati uno contro l'altro.",
    versus_rows=(("Prezzo", "Gratuito", "Da 29,95 dollari per un PC, dopo 30 giorni di prova"), ("Licenza", "Open source, MIT", "Commerciale"), ("Cache su SSD, che resta dopo un riavvio", "Sì", "Sì"), ("Cache in memoria", "No, Windows ha già la sua", "Sì"),
                 ("Scritture che passano prima dalla cache", "Sull'SSD, spente di partenza", "In memoria o su SSD, se lo scegli"), ("Windows", "11", "11, 10 e precedenti, e Server"), ("Come si inserisce", "Con il client iSCSI di Windows, senza un proprio driver nel kernel", "Con un driver filtro nel kernel"), ("Età", "Nuovo, provato su pochi computer", "Anni di versioni")),
    versus_note="Dal <a href='https://www.romexsoftware.com/en-us/primo-cache/'>sito di PrimoCache</a>, a dicembre 2026. PrimoCache è un prodotto di Romex Software, che non ha niente a che fare con questo progetto.",
    before="Prima di provarlo",
    before_list=["<b>Tieni una copia dei dati che non vuoi perdere.</b> TyreWarmer è provato a fondo, ma su pochi computer.", "<b>Non è ancora firmato.</b> Windows dice di non sapere chi l'ha fatto: scegli Ulteriori informazioni, poi Esegui comunque. Controllo intelligente delle app lo blocca, e deve essere spento.", "<b>Le partite online con un anti-cheat non sono state provate.</b> Quello di EA lascia giocare a F1 24 da soli."],
    help="L'hai provato? <a href='{repo}/blob/prototipo/CONTRIBUTING.md'>I tuoi numeri</a>, buoni o cattivi, sono la cosa più utile che puoi dare.",
    links=(("Codice", REPO), ("Guida, in inglese", DOCS + "guide.md"), ("Misure, in inglese", DOCS + "measurements.md"), ("Segnala un problema", REPO + "/issues/new?template=bug.yml"), ("Dai da mangiare al pollo laser", GIVE)),
    foot="Licenza MIT. Questa pagina non ha cookie e non traccia nessuno.",
)


def number(lang, n):
    return f"{n:.1f}".replace(".", "," if lang == "it" else ".")


def tyre(said, n, warm=1.0):
    """The one of the window. The pieces that are lit are the part that was loaded."""
    c, pieces, band = 150, 48, ""
    at = lambda r, a: f"{c + r * sin(a):.1f} {c - r * cos(a):.1f}"
    for i in range(pieces):
        a, b = 2 * pi * (i + 0.09) / pieces, 2 * pi * (i + 0.91) / pieces
        band += f'<path{" class=on" if i < warm * pieces else ""} d="M{at(105, a)}L{at(129, a)}A129 129 0 0 1 {at(129, b)}L{at(105, b)}A105 105 0 0 0 {at(105, a)}z"/>'
    return (f'<svg class="tyre" viewBox="0 0 300 300" role="img" aria-label="{said}"><circle cx="150" cy="150" r="149" fill="var(--rubber)"/><circle cx="150" cy="150" r="141" fill="var(--side)"/>'
            f'<g class="band">{band}</g><circle cx="150" cy="150" r="93" fill="var(--rubber)"/><circle cx="150" cy="150" r="86" fill="var(--cover)"/><text x="150" y="171">{n}</text></svg>')


def table(heads, rows, best):
    top = "".join(f'<th scope="col">{h}</th>' if h else "<td></td>" for h in heads)
    body = "".join(f'<tr><th scope="row">{r[0]}</th>' + "".join(f'<td{" class=best" if i == best else ""}>{v}</td>' for i, v in enumerate(r[1:], 1)) + "</tr>" for r in rows)
    return f'<div class="scroll"><table><thead><tr>{top}</tr></thead><tbody>{body}</tbody></table></div>'


def page(t):
    t = {k: v.replace("{docs}", DOCS).replace("{repo}", REPO) if isinstance(v, str) else v for k, v in t.items()}
    faq = [(q, a.replace("{docs}", DOCS)) for q, a in t["faq"]]
    up, here = "../" if t["path"] else "", ROOT + t["path"]
    english, italian = (here, ROOT + t["other"][0]) if t["lang"] == "en" else (ROOT + t["other"][0], here)
    plain = lambda s: sub(r"<[^>]+>", "", s)
    data = {"@context": "https://schema.org", "@graph": [
        {"@type": "SoftwareApplication", "name": "TyreWarmer", "url": here, "description": t["description"], "applicationCategory": "UtilitiesApplication", "operatingSystem": "Windows 11", "isAccessibleForFree": True, "inLanguage": ["en", "it"],
         "license": "https://opensource.org/license/mit", "downloadUrl": SETUP, "sameAs": REPO, "image": ROOT + "og.png", "offers": {"@type": "Offer", "price": "0", "priceCurrency": "EUR"}, "author": {"@type": "Person", "name": "DebugSultan", "url": "https://github.com/DebugSultan"}},
        {"@type": "FAQPage", "inLanguage": t["lang"], "mainEntity": [{"@type": "Question", "name": q, "acceptedAnswer": {"@type": "Answer", "text": plain(a)}} for q, a in [*faq, (t["versus"], t["versus_text"])]]}]}
    lane = lambda kind, name, n: f'<div class="lane {kind}">{tyre(name + ", " + t["tyre"].format(number(t["lang"], n)), number(t["lang"], n))}<b>{name}</b><span>{t["ready"]}</span></div>'
    pick = lambda name, title, times: f'<button type="button" aria-pressed="false" data-title="{escape(title)}" data-times="{times[0]} {times[1]}">{name}</button>'
    rows = [(n, *(number(t["lang"], v) + " s" for v in vs)) for n, *vs in t["rows"]]
    return f'''<!DOCTYPE html>
<html lang="{t["lang"]}">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>{t["title"]}</title>
<meta name="description" content="{escape(t["description"])}">
<link rel="canonical" href="{here}">
<link rel="alternate" hreflang="en" href="{english}">
<link rel="alternate" hreflang="it" href="{italian}">
<link rel="alternate" hreflang="x-default" href="{english}">
<meta property="og:type" content="website">
<meta property="og:title" content="{escape(t["title"])}">
<meta property="og:description" content="{escape(t["description"])}">
<meta property="og:url" content="{here}">
<meta property="og:image" content="{ROOT}og.png">
<meta property="og:locale" content="{"it_IT" if t["lang"] == "it" else "en_US"}">
<meta name="twitter:card" content="summary_large_image">
<link rel="icon" href="{up}icon.svg" type="image/svg+xml">
<link rel="preload" href="{up}fonts/barlow-condensed-latin-600-normal.woff2" as="font" type="font/woff2" crossorigin>
<link rel="stylesheet" href="{up}style.css">
<script type="application/ld+json">{json.dumps(data, ensure_ascii=False).replace("</", "<\\/")}</script>
</head>
<body>
<nav class="wide top"><b><img src="{up}icon.svg" alt="">TyreWarmer</b><a href="{DOCS}guide.md">{t["guide"]}</a><a href="{REPO}">{t["code"]}</a><a href="{ROOT + t["other"][0]}" hreflang="{t["other"][2]}" lang="{t["other"][2]}">{t["other"][1]}</a></nav>
<main>
<div class="wide start">
<div><h1>{t["h1"]}</h1><p class="lead">{t["lead"]}</p><a class="go" href="{SETUP}">{t["get"]}</a><p class="under">{t["under"]}</p></div>
<div class="race" data-loading="{t["loading"]}" data-ready="{t["ready"]}">
<div class="say"><h2>{t["f1"]}</h2><div class="pick" hidden>{pick("F1 24", t["f1"], F1)}{pick("BeamNG", t["beam"], BEAM)}</div></div>
<div class="lanes">{lane("cold", t["alone"], F1[0])}{lane("warm", t["warm"], F1[1])}</div>
<p class="note">{t["note"]}</p>
</div>
</div>
<div class="how"><div class="wide">
<div>{"".join(f"<h2>{h}</h2><p>{p}</p>" for h, p in t["how"])}</div>
<picture><source media="(prefers-color-scheme: dark)" srcset="{up}window-{t["lang"]}-dark.webp"><img src="{up}window-{t["lang"]}-light.webp" width="880" height="1400" loading="lazy" alt="{t["window"]}"></picture>
</div></div>
<section class="wide part"><h2>{t["numbers"]}</h2><p>{t["numbers_text"]}</p>{table(t["heads"], rows, 3)}</section>
<section class="wide part"><h2>{t["sizes"]}</h2><p>{t["sizes_text"]}</p>{table(t["size_heads"], t["size_rows"], 2)}</section>
<section class="wide part"><h2>{t["questions"]}</h2><div class="questions">{"".join(f"<div><h3>{q}</h3><p>{a}</p></div>" for q, a in faq)}</div></section>
<section class="wide part" id="primocache"><h2>{t["versus"]}</h2><p>{t["versus_text"]}</p>{table(("", "TyreWarmer", "PrimoCache"), t["versus_rows"], 0)}<p class="small">{t["versus_note"]}</p></section>
<section class="wide part" id="before"><h2>{t["before"]}</h2><ul>{"".join(f"<li>{x}</li>" for x in t["before_list"])}</ul><p class="help">{t["help"]}</p><a class="go" href="{SETUP}">{t["get"]}</a></section>
</main>
<footer><div class="wide">{"".join(f'<a href="{u}">{n}</a>' for n, u in t["links"])}<p>{t["foot"]}</p></div></footer>
<script src="{up}race.js" type="module"></script>
</body>
</html>
'''


shutil.copytree(HERE / "files", OUT, dirs_exist_ok=True)
for t in EN, IT:
    (OUT / t["path"]).mkdir(exist_ok=True)
    (OUT / t["path"] / "index.html").write_text(page(t), encoding="utf-8")
(OUT / "sitemap.xml").write_text('<?xml version="1.0" encoding="UTF-8"?>\n<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9">' + "".join(f"<url><loc>{ROOT + t['path']}</loc></url>" for t in (EN, IT)) + "</urlset>\n", encoding="utf-8")
(OUT / "robots.txt").write_text(f"User-agent: *\nAllow: /\n\nSitemap: {ROOT}sitemap.xml\n", encoding="utf-8")
