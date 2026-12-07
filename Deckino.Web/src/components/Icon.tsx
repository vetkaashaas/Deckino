import type { CSSProperties } from 'react'
import accountCircle from '@material-symbols/svg-400/outlined/account_circle.svg'
import arrowDownward from '@material-symbols/svg-400/outlined/arrow_downward.svg'
import arrowUpward from '@material-symbols/svg-400/outlined/arrow_upward.svg'
import add from '@material-symbols/svg-400/outlined/add.svg'
import backgroundGridSmall from '@material-symbols/svg-400/outlined/background_grid_small.svg'
import block from '@material-symbols/svg-400/outlined/block.svg'
import check from '@material-symbols/svg-400/outlined/check.svg'
import checkCircle from '@material-symbols/svg-400/outlined/check_circle.svg'
import chevronRight from '@material-symbols/svg-400/outlined/chevron_right.svg'
import close from '@material-symbols/svg-400/outlined/close.svg'
import cloudDone from '@material-symbols/svg-400/outlined/cloud_done.svg'
import collectionsBookmark from '@material-symbols/svg-400/outlined/collections_bookmark.svg'
import contentCopy from '@material-symbols/svg-400/outlined/content_copy.svg'
import contentPaste from '@material-symbols/svg-400/outlined/content_paste.svg'
import crown from '@material-symbols/svg-400/outlined/crown.svg'
import del from '@material-symbols/svg-400/outlined/delete.svg'
import diamond from '@material-symbols/svg-400/outlined/diamond.svg'
import documentScanner from '@material-symbols/svg-400/outlined/document_scanner.svg'
import download from '@material-symbols/svg-400/outlined/download.svg'
import driveFileMove from '@material-symbols/svg-400/outlined/drive_file_move.svg'
import edit from '@material-symbols/svg-400/outlined/edit.svg'
import favorite from '@material-symbols/svg-400/outlined/favorite.svg'
import filterList from '@material-symbols/svg-400/outlined/filter_list.svg'
import flip from '@material-symbols/svg-400/outlined/flip.svg'
import gridView from '@material-symbols/svg-400/outlined/grid_view.svg'
import home from '@material-symbols/svg-400/outlined/home.svg'
import image from '@material-symbols/svg-400/outlined/image.svg'
import keyboardArrowDown from '@material-symbols/svg-400/outlined/keyboard_arrow_down.svg'
import libraryAdd from '@material-symbols/svg-400/outlined/library_add.svg'
import layers from '@material-symbols/svg-400/outlined/layers.svg'
import link from '@material-symbols/svg-400/outlined/link.svg'
import linkOff from '@material-symbols/svg-400/outlined/link_off.svg'
import moreHoriz from '@material-symbols/svg-400/outlined/more_horiz.svg'
import openInNew from '@material-symbols/svg-400/outlined/open_in_new.svg'
import playlistAdd from '@material-symbols/svg-400/outlined/playlist_add.svg'
import progressActivity from '@material-symbols/svg-400/outlined/progress_activity.svg'
import remove from '@material-symbols/svg-400/outlined/remove.svg'
import search from '@material-symbols/svg-400/outlined/search.svg'
import sell from '@material-symbols/svg-400/outlined/sell.svg'
import share from '@material-symbols/svg-400/outlined/share.svg'
import sort from '@material-symbols/svg-400/outlined/sort.svg'
import style from '@material-symbols/svg-400/outlined/style.svg'
import trendingDown from '@material-symbols/svg-400/outlined/trending_down.svg'
import trendingFlat from '@material-symbols/svg-400/outlined/trending_flat.svg'
import trendingUp from '@material-symbols/svg-400/outlined/trending_up.svg'
import tune from '@material-symbols/svg-400/outlined/tune.svg'
import upload from '@material-symbols/svg-400/outlined/upload_file.svg'
import viewModule from '@material-symbols/svg-400/outlined/view_module.svg'
import warning from '@material-symbols/svg-400/outlined/warning.svg'
import webStories from '@material-symbols/svg-400/outlined/web_stories.svg'
import zoomIn from '@material-symbols/svg-400/outlined/zoom_in.svg'
import zoomOut from '@material-symbols/svg-400/outlined/zoom_out.svg'
import barChart from '@material-symbols/svg-400/outlined/bar_chart.svg'
import frontHand from '@material-symbols/svg-400/outlined/front_hand.svg'
import playingCards from '@material-symbols/svg-400/outlined/playing_cards.svg'
import undo from '@material-symbols/svg-400/outlined/undo.svg'
import redo from '@material-symbols/svg-400/outlined/redo.svg'
import replay from '@material-symbols/svg-400/outlined/replay.svg'
import shuffle from '@material-symbols/svg-400/outlined/shuffle.svg'
import keyboard from '@material-symbols/svg-400/outlined/keyboard.svg'
import skipNext from '@material-symbols/svg-400/outlined/skip_next.svg'
import visibilityOff from '@material-symbols/svg-400/outlined/visibility_off.svg'
import token from '@material-symbols/svg-400/outlined/token.svg'
import rotateRight from '@material-symbols/svg-400/outlined/rotate_right.svg'
import refresh from '@material-symbols/svg-400/outlined/refresh.svg'
import appStore from './brand/brand-apple.svg'
import googlePlay from './brand/brand-google-play.svg'
import typeArtifact from './types/artifact.svg'
import typeBattle from './types/battle.svg'
import typeCommander from './types/commander.svg'
import typeCreature from './types/creature.svg'
import typeEnchantment from './types/enchantment.svg'
import typeInstant from './types/instant.svg'
import typeLand from './types/land.svg'
import typePlaneswalker from './types/planeswalker.svg'
import typeSorcery from './types/sorcery.svg'
import classes from './Icon.module.css'

// Material Symbols, named as on https://fonts.google.com/icons: the app's icons (Deckino.App/src/components/icon.tsx).
// Each is imported here, so only these reach the bundle; add one by importing its SVG.
const icons = {
  account_circle: accountCircle,
  arrow_downward: arrowDownward,
  arrow_upward: arrowUpward,
  add,
  background_grid_small: backgroundGridSmall,
  block,
  check,
  check_circle: checkCircle,
  chevron_right: chevronRight,
  close,
  cloud_done: cloudDone,
  collections_bookmark: collectionsBookmark,
  content_copy: contentCopy,
  content_paste: contentPaste,
  crown,
  delete: del,
  diamond,
  document_scanner: documentScanner,
  download,
  drive_file_move: driveFileMove,
  edit,
  favorite,
  filter_list: filterList,
  flip,
  grid_view: gridView,
  home,
  image,
  keyboard_arrow_down: keyboardArrowDown,
  layers,
  library_add: libraryAdd,
  link,
  link_off: linkOff,
  more_horiz: moreHoriz,
  open_in_new: openInNew,
  playlist_add: playlistAdd,
  progress_activity: progressActivity,
  remove,
  search,
  sell,
  share,
  sort,
  style,
  trending_down: trendingDown,
  trending_flat: trendingFlat,
  trending_up: trendingUp,
  tune,
  upload_file: upload,
  view_module: viewModule,
  warning,
  web_stories: webStories,
  zoom_in: zoomIn,
  zoom_out: zoomOut,
  playing_cards: playingCards,
  bar_chart: barChart,
  front_hand: frontHand,
  undo,
  redo,
  replay,
  shuffle,
  keyboard,
  skip_next: skipNext,
  visibility_off: visibilityOff,
  token,
  rotate_right: rotateRight,
  refresh,
  // Store marks (Material Symbols has no brand icons).
  app_store: appStore,
  google_play: googlePlay,
  // Magic's card-type symbols, from the Mana font (github.com/andrewgioia/mana); the symbols are Wizards of the Coast's.
  type_artifact: typeArtifact,
  type_battle: typeBattle,
  type_commander: typeCommander,
  type_creature: typeCreature,
  type_enchantment: typeEnchantment,
  type_instant: typeInstant,
  type_land: typeLand,
  type_planeswalker: typePlaneswalker,
  type_sorcery: typeSorcery,
}

export type IconName = keyof typeof icons

// Drawn in the text colour (a mask over currentColor). Decorative unless it has a label.
export function Icon({ name, size = 20, label, className }: { name: IconName; size?: number; label?: string; className?: string }) {
  return (
    <span
      className={className ? `${classes.icon} ${className}` : classes.icon}
      style={{ '--icon': `url("${icons[name]}")`, width: size, height: size } as CSSProperties}
      role={label ? 'img' : undefined}
      aria-label={label}
      aria-hidden={label ? undefined : true}
    />
  )
}
