# Nathan's feedback: todo

Suggestions from Nathan's beta feedback (25 Nov – 6 Dec 2026) that aren't built yet.

## App and website

1. **Purchase price on owned copies** ("the price you bought it"). Binder copies have no purchase-price field, so
   there's no profit/loss against today's price. Needs an API field + migration, the edit panel on web and app, then
   the collection value pages.
2. **Owner deck links force a login.** `/decks/{id}` sends signed-out visitors to `/login` and shows signed-in
   non-owners "Deck not found" (`Deckino.Web/src/decks/DeckPage.tsx`). The public `/deck/{id}` page works. Fix:
   redirect `/decks/{id}` to `/deck/{id}` when the viewer is signed out or not the owner (the public page already
   handles private decks).
3. **Banned and Game Changer badges on cards.** Only a deck-level "Not legal" line exists, and it's hard to spot
   while scanning. Nothing marks a single card as banned. Game Changers aren't in the catalogue at all: Scryfall has
   a `game_changer` flag that `ScryfallCard.cs` doesn't read.
   - Store `game_changer` during the catalogue sync.
   - Icons for Banned (in the deck's format, Commander by default) and Game Changer on the scan tray, the card sheet,
     and deck rows on web and app.
   - Optionally, count Game Changers in the deck facts.
4. **Buy links on the wishlist** (monetisation). Join the TCGplayer affiliate program
   (https://docs.tcgplayer.com/docs/tcgplayer-affiliate-program, runs through Impact) and add a "Buy" link on
   wishlist rows on web and app, maybe on the card page too. Cardmarket has its own partner program for EUR buyers.
5. **Translations.** There's no i18n setup in the app or on the website.
6. **iOS build.** Nathan can test on an iPhone SE 3. The plan says Android first; a TestFlight build sooner would use
   that tester.
7. **Remove the 500-card scan/batch limit.** Hit while scanning bulk cards (`MaxLinesPerAdd = 500` in
   `Deckino.Api/Binders/BinderEndpoints.cs` on `POST /api/binders/{id}/cards/batch`). Early-days cap that can be
   removed now that the app is optimised.
8. **Sort collections / binders.** Add sorting options for collections (specifically sort by date added, plus other
   standard sort orders) on web and app.

## Store and launch setup

9. **Demo account for store reviewers.** A fixed demo user for Google (and Apple later), with its details in the
   review notes. Don't reset its password.
10. **Trader status** in the Play Console, so the app can be listed in the EU and UK.
11. **Leave out mainland China** when choosing countries in the store listings.
12. **Ship an update at least once every 2 years**, or Google may remove the app.
13. **Beta invites** on the Play testing track for Nathan, Brandon and Gavin.
