# Nathan's feedback: todo

Suggestions from Nathan's beta feedback (25 Nov – 6 Dec 2026) that aren't built yet.

## App and website

1. **Purchase price on owned copies** ("the price you bought it"). Binder copies have no purchase-price field, so
   there's no profit/loss against today's price. Needs an API field + migration, the edit panel on web and app, then
   the collection value pages.
2. **Banned and Game Changer badges on cards.** Only a deck-level "Not legal" line exists, and it's hard to spot
   while scanning. Nothing marks a single card as banned. Game Changers aren't in the catalogue at all: Scryfall has
   a `game_changer` flag that `ScryfallCard.cs` doesn't read.
   - Store `game_changer` during the catalogue sync.
   - Icons for Banned (in the deck's format, Commander by default) and Game Changer on the scan tray, the card sheet,
     and deck rows on web and app.
   - Optionally, count Game Changers in the deck facts.
3. **Buy links on the wishlist** (monetisation). Join the TCGplayer affiliate program
   (https://docs.tcgplayer.com/docs/tcgplayer-affiliate-program, runs through Impact) and add a "Buy" link on
   wishlist rows on web and app, maybe on the card page too. Cardmarket has its own partner program for EUR buyers.
4. **Translations.** There's no i18n setup in the app or on the website.
5. **iOS build.** Nathan can test on an iPhone SE 3. The plan says Android first; a TestFlight build sooner would use
   that tester.
6. **Remove the 500-card scan/batch limit.** Hit while scanning bulk cards (`MaxLinesPerAdd = 500` in
   `Deckino.Api/Binders/BinderEndpoints.cs` on `POST /api/binders/{id}/cards/batch`). Early-days cap that can be
   removed now that the app is optimised.
7. **Sort collections / binders.** Add sorting options for collections (specifically sort by date added, plus other
   standard sort orders) on web and app.
8. **Drop `PrintingConfirmed` from the binder API DTOs.** The DB column is already dropped (`DropBinderPrintingConfirmed`),
   and `BinderCardDetail.PrintingConfirmed` is hardcoded to `true` in `Deckino.Api/Binders/BinderEndpoints.cs` so older
   Android `<= 0.1.3` installs don't flag every card as unchecked. Remove `PrintingConfirmed` from `BinderCardDetail` and
   `BinderCardRequest` and regenerate OpenAPI types once everyone has updated past `0.1.3`.
