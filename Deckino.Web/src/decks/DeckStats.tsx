import { Collapse, Tooltip, UnstyledButton } from '@mantine/core'
import { Icon } from '../components/Icon'
import { ManaSymbols } from '../components/ManaSymbols'
import { useRemembered } from '../components/useRemembered'
import { OpeningOdds } from '../goldfish/OpeningOdds'
import { deckStats, type DeckSections } from './deck'
import classes from './DeckStats.module.css'

const colorNames: Record<string, string> = { W: 'White', U: 'Blue', B: 'Black', R: 'Red', G: 'Green' }

// Whether the full stats are open, remembered in this browser.
export function useStatsShown() {
  const [shown, setShown] = useRemembered('deckino.deckStats', ['open', 'closed'], 'closed')
  const open = shown === 'open'
  return [open, () => setShown(open ? 'closed' : 'open')] as const
}

// The owner's deck header: the average mana value among the deck's facts (the lands are in the jump links), and a
// quiet Show stats that opens the full stats under the header (DeckStatsPanel).
export function DeckStatsSummary({ deck, open, onToggle }: { deck: DeckSections; open: boolean; onToggle: () => void }) {
  const stats = deckStats(deck)
  const spells = stats.curve.reduce((a, b) => a + b, 0)
  return (
    <>
      {spells > 0 && <span data-testid="stats-summary">{stats.averageManaValue.toFixed(2)} average mana value</span>}
      <UnstyledButton className={classes.textToggle} aria-expanded={open} aria-controls="deck-stats" onClick={onToggle}>
        {open ? 'Hide stats' : 'Show stats'}
        <Icon name="keyboard_arrow_down" size={18} className={classes.toggleChevron} data-open={open || undefined} />
      </UnstyledButton>
    </>
  )
}

export function DeckStatsPanel({ deck, open }: { deck: DeckSections & { format: string }; open: boolean }) {
  return (
    <Collapse expanded={open} id="deck-stats" role="region" aria-label="Deck stats">
      <div className={classes.panel}>
        <DeckStats deck={deck} />
      </div>
    </Collapse>
  )
}

// The deck at a glance in one line: the average mana value, lands and spells. It opens the full
// stats below it; open or closed is remembered in this browser. The public deck page's.
export function DeckStatsLine({ deck }: { deck: DeckSections & { format: string } }) {
  const [open, toggle] = useStatsShown()
  const stats = deckStats(deck)
  const spells = stats.curve.reduce((a, b) => a + b, 0)
  return (
    <section className={classes.line} aria-label="Deck stats">
      <UnstyledButton className={classes.summary} aria-expanded={open} onClick={toggle}>
        <span className={classes.summaryText}>
          {spells > 0 && (
            <>
              <span className={classes.long}>Mana value {stats.averageManaValue.toFixed(2)} on average · </span>
              <span className={classes.short}>Avg MV {stats.averageManaValue.toFixed(2)} · </span>
            </>
          )}
          {stats.lands} {stats.lands === 1 ? 'land' : 'lands'} · {spells} {spells === 1 ? 'spell' : 'spells'}
        </span>
        <span className={classes.toggle}>
          <span className={classes.long}>{open ? 'Hide stats' : 'Show stats'}</span>
          <span className={classes.short}>{open ? 'Hide' : 'Stats'}</span>
          <Icon name="keyboard_arrow_down" size={18} className={classes.toggleChevron} data-open={open || undefined} />
        </span>
      </UnstyledButton>
      <Collapse expanded={open}>
        <DeckStats deck={deck} />
      </Collapse>
    </section>
  )
}

// The deck's full stats, like the stats strip on the big deck builders: the mana curve of its spells, the colours
// its costs ask for, and its card types. Each bar has a tooltip; the numbers are also written out for screen readers.
export function DeckStats({ deck }: { deck: DeckSections & { format: string } }) {
  const stats = deckStats(deck)
  const tallest = Math.max(1, ...stats.curve)
  const pipTotal = Object.values(stats.pips).reduce((a, b) => a + b, 0)
  const colors = Object.entries(stats.pips).filter(([, n]) => n > 0)

  return (
    <div className={classes.root}>
      <div className={classes.block}>
        <h3 className={classes.heading}>
          Mana curve <span className={classes.aside}>average {stats.averageManaValue.toFixed(2)}</span>
        </h3>
        <ol className={classes.curve} aria-label="Spells by mana value">
          {stats.curve.map((count, mv) => {
            const label = `${count} ${count === 1 ? 'spell' : 'spells'} at mana value ${mv === 7 ? '7 or more' : mv}`
            return (
              <Tooltip key={mv} label={label} withArrow openDelay={80}>
                <li className={classes.column} aria-label={label}>
                  <span className={classes.value}>{count || ''}</span>
                  <span className={classes.track}>
                    <span className={classes.bar} style={{ transform: `scaleY(${count / tallest})` }} />
                  </span>
                  <span className={classes.mv}>{mv === 7 ? '7+' : mv}</span>
                </li>
              </Tooltip>
            )
          })}
        </ol>
      </div>

      <div className={classes.block}>
        <h3 className={classes.heading}>
          Colours <span className={classes.aside}>{stats.lands} {stats.lands === 1 ? 'land' : 'lands'}</span>
        </h3>
        {colors.length === 0 ? (
          <p className={classes.none}>No coloured mana symbols yet.</p>
        ) : (
          <ul className={classes.list} aria-label="Coloured mana symbols">
            {colors.map(([c, n]) => {
              const share = Math.round((n / pipTotal) * 100)
              return (
                <li key={c} className={classes.pipRow} aria-label={`${colorNames[c]}: ${share}% of coloured symbols`}>
                  <span className={classes.symbol}>
                    <ManaSymbols text={`{${c}}`} />
                  </span>
                  <span className={classes.track} data-horizontal>
                    <span className={classes.bar} data-color={c} style={{ transform: `scaleX(${share / 100})` }} />
                  </span>
                  <span className={classes.share}>{share}%</span>
                </li>
              )
            })}
          </ul>
        )}
      </div>

      <div className={classes.block}>
        <h3 className={classes.heading}>Types</h3>
        {stats.types.length === 0 ? (
          <p className={classes.none}>No cards yet.</p>
        ) : (
          <dl className={classes.types}>
            {stats.types.map((t) => (
              <div key={t.label} className={classes.type}>
                <dt>{t.label}</dt>
                <dd>{t.count}</dd>
              </div>
            ))}
          </dl>
        )}
      </div>

      <div className={classes.block} data-wide>
        <OpeningOdds mainboard={deck.mainboard} format={deck.format} />
      </div>
    </div>
  )
}
