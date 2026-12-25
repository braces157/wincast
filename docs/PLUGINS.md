# Plugins

Wincast has 96 small built-in tools. Type a plugin's word in the search box, a space, and what you want. Everything can be turned off in **Settings → Plugins**, one by one, by topic or all at once.

Some plugins recognize input directly, such as `2d6` or `5pm london in tokyo`. Actions that use the internet run only when selected.

## Everyday

| Plugin | Words | Example | What it does |
| :--- | :--- | :--- | :--- |
| Emoji | `emoji` `em` | `emoji fire` | Find an emoji by name or feeling and paste it |
| Timer | `timer` `countdown` | `timer 10m tea` | Countdown with an alarm when it ends |
| Reminder | `remind` `reminder` | `remind 17:30 call mom` | An alarm at a time of day or after a while |
| Stopwatch | `stopwatch` | `stopwatch` | Start, pause and reset |
| To-Do List | `todo` | `todo buy milk` | Quick to-dos, saved on this PC |
| Quick Notes | `note` `notes` | `note door code 4711` | Save a line of text and find it again |
| Date Calculator | `date` `days` | `date +45 days` | Add days to a date, or count the days between two dates |
| World Clock | `time` `tz` | `time 5pm london in tokyo` | The time around the world, and time zone conversion |
| Calendar | `cal` `calendar` | `cal march 2027` | Month calendar with week numbers |
| Age Calculator | `age` `birthday` | `age 1999-05-04` | Age in years and days, and the next birthday |
| Percentages | `percent` `pct` | `percent 45 of 60` | Percent of, percent change and discounts |
| Tip Calculator | `tip` | `tip 85 20% 4` | Tip, total and an even split |
| Loan Calculator | `loan` `mortgage` | `loan 300000 5.5% 30y` | Monthly payment and total interest |
| Savings Growth | `invest` `savings` | `invest 1000 7% 10y 100` | Compound interest with monthly deposits |
| Dice | `roll` `dice` | `roll 2d6` | Roll any dice, such as 2d6 or 3d8+4 |
| Coin Flip | `coin` `flip` | `coin` | Heads or tails, once or many times |
| Random Picker | `pick` `shuffle` | `pick pizza, sushi, tacos` | Pick one item from a list, or shuffle it |
| Random Number | `random` `rand` | `random 1 100` | A random number in any range |

## Text

| Plugin | Words | Example | What it does |
| :--- | :--- | :--- | :--- |
| Symbols | `symbol` `sym` | `symbol arrow` | Arrows, math, currency, Greek and other special characters |
| Kaomoji | `kaomoji` `face` | `kaomoji shrug` | Text faces, such as the shrug and the table flip |
| Change Case | `case` `slug` | `case hello big world` | camelCase, snake_case, Title Case, URL slug and more |
| Text Statistics | `count` `wc` | `count` | Words, characters, lines and reading time |
| Line Tools | `lines` `sort` | `lines` | Sort, dedupe, reverse, number or join copied lines |
| Extract from Text | `extract` | `extract` | Pull emails, links, numbers and IP addresses out of copied text |
| Paste as Plain Text | `plain` | `plain` | Paste without fonts, colors, links or line breaks |
| Text from Image | `ocr` | `ocr` | Copy the text in a screenshot or picture |
| Read Aloud | `say` `speak` | `say hello there` | Speak typed or copied text with a Windows voice |
| Compare Copied Text | `diff` `compare` | `diff` | Line-by-line difference of the last two copied texts |
| Find and Replace | `replace` | `replace old with new` | Replace text in the clipboard |
| Lorem Ipsum | `lorem` | `lorem 3` | Placeholder paragraphs or words |
| Fancy Text | `fancy` | `fancy hello` | Bold, italic, script and other Unicode styles |
| Morse Code | `morse` | `morse sos` | Text to Morse and back |
| Phonetic Alphabet | `nato` `spell` | `nato wincast` | Spell a word with Alfa, Bravo, Charlie |
| Numbers in Words | `words` `spellout` | `words 1234.56` | Write a number out, as on a check |
| Roman Numerals | `roman` | `roman 2027` | Convert to and from Roman numerals |
| QR Code | `qr` | `qr https://example.com` | Turn text, a link or Wi-Fi details into a QR code |
| Countries | `country` | `country vietnam` | Calling codes, currencies, capitals and domains |
| Periodic Table | `element` | `element gold` | Symbol, number and weight of every element |

## Developer

| Plugin | Words | Example | What it does |
| :--- | :--- | :--- | :--- |
| JSON Formatter | `json` | `json {"a":[1,2]}` | Format, minify and check JSON |
| Table Converter | `table` `csv` | `table` | Turn copied cells or CSV into Markdown, JSON or CSV |
| Base64 | `base64` `b64` | `base64 hello` | Encode and decode Base64 |
| URL Encoder | `urlencode` `urldecode` | `urlencode a b&c` | Encode and decode percent-escapes |
| HTML Entities | `html` | `html <b>Tom & Jerry</b>` | Escape and unescape HTML |
| String Escaper | `escape` `unescape` | `escape it's "quoted"` | Quote text for JSON, SQL, PowerShell and shells |
| JWT Viewer | `jwt` | `jwt eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0In0.c2ln` | Read the claims and expiry of a token, offline |
| Hashes and Checksums | `hash` `checksum` `md5` `sha256` | `hash hello` | MD5, SHA-1, SHA-256, SHA-512, BLAKE3 and CRC-32 of text or a file |
| ID Generator | `ids` `ulid` `nanoid` | `ids` | UUID v7, ULID, Nano ID and random hex secrets |
| Passphrase Generator | `passphrase` `phrase` | `passphrase 5` | Memorable passphrases from 2048 words |
| PIN Generator | `pin` | `pin 6` | Random numeric codes |
| Number Bases | `base` `hex` `bin` `oct` | `base 255` | Decimal, hex, binary and octal |
| Unix Time | `ts` `unixtime` | `ts 1700000000` | Convert Unix timestamps to dates and back |
| CSS Units | `px` `rem` | `px 24` | Convert px, rem and pt |
| Aspect Ratio | `ratio` `aspect` | `ratio 1920x1080` | Simplify and scale image sizes |
| Statistics | `stats` `avg` `sum` | `stats 3 1 4 1 5` | Sum, average, median and spread of a list of numbers |
| Factors and Primes | `factor` `gcd` `lcm` | `factor 360` | Prime factors, common divisor and multiple |
| Color Tools | `color` `colour` | `color tomato` | CSS color names, shades, tints and matching colors |
| Screen Color Picker | `eyedropper` `pickcolor` | `eyedropper` | Click any pixel to copy its hex code |
| Contrast Checker | `contrast` | `contrast #777 white` | WCAG contrast ratio of two colors |
| Cron Explainer | `cron` | `cron 0 9 * * 1-5` | Say a cron schedule in words and list the next runs |
| File Permissions | `chmod` | `chmod 755` | Convert chmod numbers and rwx letters |
| Subnet Calculator | `cidr` `subnet` | `cidr 192.168.1.0/24` | Range, mask and host count of a network |
| Unicode Inspector | `unicode` `char` | `unicode check mark` | Look up characters by name, code point or in copied text |
| HTTP Status Codes | `http` | `http 429` | What each status code means |
| Well-Known Ports | `wellknown` `portinfo` | `portinfo 5432` | Which service usually uses a port |
| MIME Types | `mime` | `mime webp` | Content type of a file extension |
| ASCII Table | `ascii` | `ascii A` | Codes of the ASCII characters |
| Recent Projects | `proj` `projects` | `proj` | Open recent VS Code, Cursor, VSCodium and Windsurf projects |
| SSH Hosts | `ssh` | `ssh` | Connect to a host from your SSH config |
| WSL | `wsl` | `wsl` | Open a Linux distribution or its files |

## System

| Plugin | Words | Example | What it does |
| :--- | :--- | :--- | :--- |
| Windows Settings and Tools | `settings` `win` | `win bluetooth` | Jump to any settings page, control panel or admin tool |
| Known Folders | `folder` `dir` | `folder downloads` | Downloads, AppData, Startup, the hosts file and more |
| Recent Files | `recent` | `recent` | Files you opened lately, newest first |
| Games | `game` `games` | `game` | Start an installed Steam or Epic game |
| Volume | `vol` `volume` | `vol 40` | Set the volume to an exact level |
| Microphone | `mic` | `mic` | Mute the microphone or set its level |
| Brightness | `bright` `brightness` | `bright 70` | Set the brightness of a laptop screen |
| Keep Awake | `awake` `caffeine` | `awake 2h` | Stop the PC and screen from sleeping, with an optional end |
| Always on Top and Opacity | `ontop` `opacity` | `ontop` | Pin a window above the others or make it see-through |
| Battery | `battery` | `battery` | Charge, time left and the Windows health report |
| Shutdown Timer | `shutdown` | `shutdown 45m` | Shut down or restart after a while |
| Power Plans | `powerplan` | `powerplan` | Switch between power plans |
| Disk Space | `disk` `storage` | `disk` | Free space on every drive |
| System Info | `sysinfo` `uptime` | `sysinfo` | Uptime, memory, processor and Windows version |
| Environment Variables | `env` | `env path` | Search and copy environment variables |
| Windows Shortcuts | `shortcut` `keys` | `shortcut screenshot` | Find the keyboard shortcut for something |

## Web & Network

| Plugin | Words | Example | What it does |
| :--- | :--- | :--- | :--- |
| Web Searches | `search` `ddg` `bing` `yt` `wiki` `maps` `img` `tr` `news` `scholar` `reddit` `tw` `amazon` `ebay` `imdb` `spotify` `twitch` `so` `npm` `pypi` `docsrs` `nuget` `docker` `hf` `mslearn` `caniuse` `hn` `wa` `archive` | `yt lofi beats` | Search 28 sites, from YouTube to Stack Overflow |
| Browser Bookmarks | `bm` `bookmark` | `bm docs` | Search bookmarks of Chrome, Edge, Brave, Vivaldi, Opera and Firefox |
| Clean Links | `clean` `untrack` | `clean` | Remove tracking parameters from a link |
| Weather | `weather` | `weather hanoi` | Current weather and a seven-day forecast |
| Dictionary | `define` `dict` | `define serendipity` | Definitions and synonyms of English words |
| IP Addresses | `ip` `myip` | `ip` | Local and public addresses, gateway, DNS and MAC |
| Listening Ports | `port` | `port 3000` | See which program uses a port and end it |
| Wi-Fi Passwords | `wifi` | `wifi` | Copy the password of a saved network or share it as a QR code |
| DNS Lookup | `dns` `nslookup` | `dns example.com` | A, AAAA, CNAME, MX, NS and TXT records |
| Ping | `ping` | `ping 1.1.1.1` | Test whether a host answers and how fast |
| Download Time | `download` `dl` | `download 50gb 100mbps` | How long a download takes at a given speed |
