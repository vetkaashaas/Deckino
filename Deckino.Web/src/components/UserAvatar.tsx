import { useState } from 'react'
import type { AvatarCrop } from '../generated'
import classes from './UserAvatar.module.css'

export function UserAvatar({
  username,
  avatarUrl,
  crop,
  size = 'md',
  className,
}: {
  username: string
  avatarUrl?: string | null
  crop?: AvatarCrop | null
  size?: 'xs' | 'sm' | 'md' | 'lg'
  className?: string
}) {
  const [failedUrl, setFailedUrl] = useState<string | null>(null)
  const showImage = Boolean(avatarUrl) && failedUrl !== avatarUrl
  const x = (crop?.x ?? 0.5) * 100
  const y = (crop?.y ?? 0.5) * 100
  const zoom = crop?.zoom ?? 1

  return (
    <span className={`${classes.avatar} ${classes[size]}${className ? ` ${className}` : ''}`} aria-hidden="true">
      {showImage ? (
        <img
          src={avatarUrl!}
          alt=""
          className={classes.image}
          style={{
            objectPosition: `${x}% ${y}%`,
            transform: zoom > 1 ? `scale(${zoom})` : undefined,
            transformOrigin: `${x}% ${y}%`,
          }}
          loading="lazy"
          onError={() => setFailedUrl(avatarUrl!)}
        />
      ) : (
        username.slice(0, 1).toUpperCase()
      )}
    </span>
  )
}
