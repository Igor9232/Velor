# Kako objaviti Velor stranicu na `velor.voidown.com` (0 € troška, bez diranja `voidown.com`)

Ne treba ti nova domena! Subdomena **`velor.voidown.com`** je potpuno besplatna, profesionalna (izgleda kao proizvod tvog studija/brenda), ima automatski HTTPS certifikat i **nimalo ne utječe na postojeću stranicu na `voidown.com`**.

Kad Velor ostvari prve 2–3 prodaje, po želji možeš kupiti zasebnu domenu (~10 €/god) i napraviti 301 preusmjeravanje s `velor.voidown.com` bez gubitka linkova.

---

## Opcija A: Cloudflare Pages (NAJBRŽE ako ti je `voidown.com` već na Cloudflareu — 2 minute)

1. Prijavi se na [Cloudflare Dashboard](https://dash.cloudflare.com) → **Workers & Pages** → **Create** → **Pages** → **Direct Upload** (ili poveži GitHub repo).
2. Nazovi projekt `velor-site` i povuci cijelu mapu `site/` iz ovog repozitorija.
3. Nakon deploya otvori tab **Custom domains** → **Set up a custom domain** → upiši `velor.voidown.com`.
4. Cloudflare automatski dodaje `CNAME` zapis `velor -> velor-site.pages.dev` i izdaje besplatni SSL certifikat.
   - Tvoj glavni sajt `voidown.com` i svi postojeći DNS zapisi ostaju **100 % netaknuti**.

---

## Opcija B: GitHub Pages (0 €, odmah uz tvoj postojeći `Igor9232/Velor` repo)

1. U javnom repozitoriju **`Igor9232/Velor`** napravi mapu `docs/` (ili posebnu granu `gh-pages`) i kopiraj u nju sadržaj mape `site/` (uključujući datoteku `CNAME` u kojoj već piše `velor.voidown.com`).
2. Na GitHubu otvori `Igor9232/Velor` → **Settings** → **Pages**:
   - **Source:** Deploy from a branch (`main` → `/docs` ili `gh-pages` → `/ (root)`).
   - **Custom domain:** upiši `velor.voidown.com` i klikni **Save**.
3. U DNS postavkama domene `voidown.com` (kod tvog registrara ili na Cloudflareu) dodaj **samo jedan novi zapis**:
   | Tip | Name / Host | Target / Value | Proxy (ako je Cloudflare) |
   |---|---|---|---|
   | `CNAME` | `velor` | `igor9232.github.io` | DNS only (sivi oblak) dok GitHub izda certifikat |
4. Nakon 2–5 minuta u GitHub Pages postavkama uključi **Enforce HTTPS**. Gotovo!

---

## Demo video, pravni tekstovi i e-mail

1. **Demo video (17,5 sekundi)**
   Gotov video i naslovna slika već su u mapi `site/assets/`. Za novu verziju pokreni `npm ci`, `npm run check` i `npm run render` u mapi `scripts/website-film/`. Naredba `ffmpeg` mora biti dostupna u varijabli `PATH`. Remotion koristi snimke sučelja Velora 0.4.0 iz mape `site/assets/screens/` i separacije boja iz `site/assets/plates/`. Ako mijenjaš trajanje kadrova, uskladi vremena engleskih i hrvatskih titlova u funkciji `prepareFilm` u datoteci `site/site.js`.
2. **Pravni tekstovi i fontovi:**
   Velor je besplatan (bez naplate na stranici). `site/legal/` sadrži kopije `packaging/LICENSE.txt`, `packaging/LICENCA-hr.txt` i `packaging/THIRD-PARTY-NOTICES.txt`: nakon svake promjene tih datoteka kopiraj ih ponovno. Fontovi su u `site/assets/fonts/` (podskup, WOFF2, OFL), bez zahtjeva prema Googleu.
3. **E-mail podrške:**
   Uključi besplatni e-mail forwarding na `voidown.com` (Cloudflare Email Routing je 0 €): `support@voidown.com` → tvoj osobni Gmail/Proton.
