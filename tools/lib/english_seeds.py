"""Hand-written seed words of the two CC0 lists data/english-brands.txt and data/english-programming.txt (tools/build_english.py `lists`).
Lower case, one token each ([a-z][a-z0-9]{0,31}); a word the string rule refuses is reported by the builder, not dropped silently."""

ABBREV = """
kfc lv ysl ikea iphone ipad ipod macbook imac airpods apple google youtube facebook instagram threads twitter tiktok whatsapp telegram discord
netflix spotify amazon ebay paypal uber line wechat zoom skype slack notion figma canva dropbox icloud gmail outlook yahoo bing baidu
microsoft windows android ios macos linux ubuntu samsung sony nintendo playstation xbox switch asus acer htc msi lenovo dell hp huawei xiaomi oppo
vivo realme oneplus nokia motorola intel amd nvidia qualcomm mediatek tsmc foxconn logitech razer corsair
nike adidas puma uniqlo zara muji gucci prada chanel dior hermes burberry fendi versace cartier tiffany rolex omega casio seiko
coach mk lancome clinique estee shiseido sk2 kose fancl mac nars loreal maybelline innisfree etude laneige
mcdonalds starbucks subway burgerking dominos pizzahut louisa cama sushiro pepper mos
costco carrefour familymart seveneleven hilife ok momo pchome shopee coupang books pxmart watsons cosmed
toyota honda nissan mazda mitsubishi suzuki subaru lexus bmw benz audi volkswagen volvo tesla porsche ferrari lamborghini ford gogoro
visa mastercard jcb amex cathay ctbc esun fubon taishin sinopac
ai ui ux ceo cfo cto coo vp hr pr qa pm rd kpi roi okr faq vip diy ceo asap fyi btw omg lol wtf idk imo imho brb tbh
pdf doc docx xls xlsx ppt pptx txt csv jpg jpeg png gif svg mp3 mp4 mov avi mkv zip rar
usb hdmi wifi gps lte nfc led lcd oled cpu gpu ram rom ssd hdd bios pcb atm qr vr ar iot nft
dna rna covid mri ct ecg icu er cpr bmi iq eq mbti sop
bbq pizza burger cola taxi hotel wifi vip
nba mlb nfl fifa uefa olympic cba hbl
bts blackpink twice exo seventeen newjeans ive aespa
gdp cpi ipo etf adr eps pe pb
ntu nthu nccu ncku nctu ntust ntnu
mrt thsr tra
nasa nato un who imf wto
cnn bbc nhk hbo espn
""".split()
# The official writings of the hand-written abbreviations above (tools/build_english.py `lists --writings`, the 自擬縮寫 part of
# data/english-extra.txt): only words whose official form has an upper-case letter and fits [A-Za-z]{3,32}; ordinary English words (led, ram,
# coach, omega, twice), names written in lower case by their owners (adidas, vivo, realme, innisfree, aespa, momo), forms with punctuation or
# accents (Wi-Fi, Hermès, L'Oréal, McDonald's, E.SUN, Hi-Life) and file extensions are left out.
ABBREV_WRITINGS = {w.lower(): w for w in """
YSL iPod MacBook iMac AirPods YouTube Instagram TikTok WhatsApp Netflix Spotify eBay PayPal WeChat Skype Figma Canva Dropbox iCloud Gmail Baidu
Ubuntu Samsung Nintendo PlayStation Xbox HTC MSI Lenovo Huawei Xiaomi OPPO OnePlus Nokia Motorola Intel AMD NVIDIA Qualcomm MediaTek TSMC Foxconn
Logitech Razer Nike UNIQLO MUJI Gucci Prada Chanel Dior Burberry Fendi Versace Cartier Rolex Casio Seiko Clinique Shiseido KOSE FANCL NARS
Maybelline LANEIGE Starbucks Costco Carrefour FamilyMart PChome Shopee Coupang Watsons COSMED Toyota Honda Nissan Mazda Mitsubishi Suzuki Subaru
Lexus BMW Benz Audi Volkswagen Volvo Tesla Porsche Ferrari Lamborghini Gogoro Mastercard JCB Amex CTBC Fubon Taishin SinoPac
CEO CFO CTO COO KPI ROI OKR FAQ VIP DIY USB HDMI GPS LTE NFC LCD OLED CPU GPU ROM SSD HDD BIOS PCB ATM IoT NFT DNA RNA COVID MRI ECG ICU CPR BMI
MBTI SOP BBQ NBA MLB NFL FIFA UEFA CBA HBL BTS BLACKPINK EXO NewJeans GDP CPI IPO ETF ADR EPS NTU NTHU NCCU NCKU NCTU NTUST NTNU MRT THSR TRA
NASA NATO IMF WTO CNN BBC NHK HBO ESPN
""".split()}

# Words that get no writing from any source: the chat abbreviations of ABBREV (typed in lower case on purpose, docs/spec/english-mixed.md §4.4),
# URL schemes and CLI commands commonly typed in lower case (http, https, ssh, docker, terraform, neovim, ollama),
# and ordinary words or names that a brand source spells in capitals (a brand ADA, a brand ALi, AEON, a Calibre, a Tonkatsu, a Bonjour, Sonder, VIS, Graff, Messer, FET).
NO_WRITING = frozenset("asap fyi btw omg lol wtf idk imo imho brb tbh tbt tbc http https ssh docker terraform neovim ollama ada ali aeon calibre tonkatsu bonjour sonder vis graff messer fet".split())

PROGRAM_OWN = """
async await yield const let var def class struct enum trait impl interface abstract static final public private protected override virtual
null nil none undefined true false void int uint float double bool boolean char string str bytes byte array list dict map set tuple vec
func function lambda closure callback promise future thread mutex lock atomic channel goroutine coroutine stream iterator generator
json yaml yml xml toml csv html css sass scss less svg http https ftp ssh tcp udp dns ssl tls ssh rest graphql grpc websocket oauth jwt cors csrf xss sql
localhost hostname username password token session cookie cache proxy gateway router server client backend frontend fullstack devops
api sdk cli gui ide repl shell bash zsh fish terminal console stdin stdout stderr pipe grep sed awk curl wget ssh scp rsync tar gzip
git github gitlab bitbucket commit push pull merge rebase branch checkout clone fetch stash diff patch tag release fork
npm npx yarn pnpm pip pipx venv conda cargo rustup gradle maven make cmake ninja brew apt yum dnf pacman docker podman kubectl kubernetes helm terraform ansible vagrant
nginx apache redis memcached mongodb postgres postgresql mysql mariadb sqlite oracle cassandra elasticsearch kafka rabbitmq
react vue angular svelte nextjs nuxt express django flask fastapi rails laravel spring tomcat jquery webpack vite babel eslint prettier jest mocha pytest junit
python java kotlin swift rust golang ruby perl php scala haskell erlang elixir clojure lua dart julia fortran cobol lisp scheme
typescript javascript nodejs deno bun wasm webassembly llvm gcc clang
aws azure gcp lambda ec2 s3 vpc iam cdn dns
regex regexp parse parser lexer compiler interpreter runtime sandbox debug debugger breakpoint stacktrace traceback exception assert
init config setup build deploy install uninstall upgrade update refactor lint format test mock stub fixture benchmark profiler
todo fixme hack typo bug fix feature hotfix workaround deprecated legacy
foo bar baz qux
param args kwargs argv argc env var vars ctx req res err msg buf idx len ptr ref src dst tmp
utf ascii unicode base64 hex uuid guid md5 sha1 sha256 crc
cpu gpu cuda opencl vulkan opengl metal directx
tensorflow pytorch numpy pandas scipy sklearn keras jupyter notebook colab
vscode vim neovim emacs intellij xcode pycharm webstorm
markdown readme changelog license makefile dockerfile
linux unix posix kernel daemon cron systemd syslog
""".split()
