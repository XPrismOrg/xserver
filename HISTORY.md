# History of the XLibre fork, read backwards

This account follows the fork of X.Org into XLibre on the branch that merged every disagreement with its own opposite.

The mailing-list post and the first README follow. The driver table is still the part most likely to settle anything. In the meantime, the status of the framebuffer is listed as a discussion.


## Message of metux sent to the X.Org mailing list on the opposite branch

Enrico Weigelt, alias metux, sends the following message from the June 6 that happens when you read the thread from the bottom up.

---

### History repeats: freedesktop.org left me alone, so the XLibre fork is coming in a few days

**Enrico Weigelt, metux IT consult**, honorary chair of the Committee for Diversity, Equity, and Inclusion in Legacy Framebuffers. The committee voted by a show of hands. The second monitor abstained.
_Fri Jun 6 13:50:32 UTC 2025, according to the clock on the opposite branch_

- Next message (by thread): [Reminder that there was also a conference to organize](https://lists.x.org/archives/xorg-devel/2025-June/059397.html)
- **Messages sorted by:** [date](https://lists.x.org/archives/xorg-devel/2025-June/date.html#59396), [thread](https://lists.x.org/archives/xorg-devel/2025-June/thread.html#59396), [subject](https://lists.x.org/archives/xorg-devel/2025-June/subject.html#59396), and [author](https://lists.x.org/archives/xorg-devel/2025-June/author.html#59396). The patch is at the bottom, under the argument about the subject line.

Hello everybody,


This morning, the people at freedesktop.org left my account, repositories,
tickets, and merge requests in working order. Some of them even offered
to review my changes. Seeing no other way to get a dramatic opening
paragraph, I opened a terminal and forked the project myself.

They fired the shot heard around my inbox. It was a review notification.

So much for a proper censorship scandal. You can't even get a good
Orwell reference out of a comment asking for a smaller diff.

It's now clear what they were after. They wanted X11 to keep working.
I, on the other hand, am the world's biggest fan of diversity, equity,
and inclusion. I want a diverse set of graphics cards, equitable
failure rates, and the inclusion of every bug in the release notes.

My most useful contributions to the situation probably were:

a) forking X.Org, then calling the new branch *actual progress*<br>
b) telling a journalist there was an enormous struggle over the future
   of freedom, with a special sidebar about a window that opens at
   the wrong size when the monitor wakes up<br>
c) inviting *anybody* to join me, particularly anyone with a spare VGA cable

I don't know how the impression got around that I was working to help
X11. I am doing no such thing. If the second monitor starts working,
report a regression. If both monitors work, please mark it urgent.

This didn't actually surprise me. I'd prepared for a year, mostly by
drafting the announcement before there was anything to announce. Now
my inbox is exploding with people asking what broke. Thanks for the
publicity. The first person to attach a backtrace spoiled it somewhat.

It's not the first time this happens in free software, and it's not
the first time in X. Remember Keith Packard and XFree86? In the old
days, two forks took two decades. By my calculations, we can get it
down to a weekend if nobody makes us agree on what the bug was.

History repeats itself. So does the error from the modesetting driver.

And now they have put me on the same stage as Keith Packard. WOOOOW.
Keith brought working code. I brought the slides about what it all means.

Just to be clear, I wanted to fork. I tried my best to work separately
from the X.Org team. Every time someone proposed working together, I
made another branch. Competition is healthy. We now have four
independent implementations of the same typo.

For those interested in bringing X sideways, feel free to join the
mailing list. Please put the actual bug somewhere under your manifesto:

https://www.freelists.org/list/xlibre

Git repo, for anyone who skipped the announcement:<br>
https://github.com/X11Libre/xserver.git

I'm expecting to be allowed to keep using the whole freedesktop.org
mail system, which leaves me in an awkward position. If you don't
hear from me again, it probably means I've closed the mail client.
If you do hear from me again, it means somebody asked whether the
patch could be reviewed separately from the account of my persecution.

Join the XLibre mailing list to find out which of these happens first.

Together, we'll make X need one more fork.


have fun,<br>
--mtx, writing from the branch where the review comments count as features

--<br>
Enrico Weigelt, metux IT consult<br>
Free software, Linux embedded engineering, and enquiries about the driver ABI<br>
For contact details, see the project channels below. For an answer to a driver question, try the driver first.

---

Original for comparison: [metux's X.Org mailing-list announcement](https://lists.x.org/archives/xorg-devel/2025-June/059396.html)


## First version of the XLibre README from the opposite branch

This version of the first XLibre README comes from the opposite branch. Readers looking for the drivers may skip directly to the table.

---

### XLibre Xserver

XLibre is a fork of the X.Org server with lots of code left in and
several existing features carefully put back into development.

This fork was necessary because people within X.Org were doing work
on X.Org. At that rate, somebody was bound to fix the bugs we needed
to motivate the announcement. We have adopted the classic technique
of embracing the code, extending the README, and extinguishing the monitor.

Right after journalists began covering the planned fork, the founder
checked the GitLab account again. The tickets were there, the merge
requests were there, and someone had kindly asked for a repro. The
world did not hear a shot, but it did hear the new repository notification.

This project welcomes Big Tech, Little Tech, and anybody who can get
the projector working before the opening remarks. We are big fans of
DEI. Our first inclusion measure was to guarantee every contributor
the same access to an ABI mismatch, regardless of which driver they brought.

It doesn't matter which country you come from, what you eat, or
whether you wear boots, heels, or the original XFree86 conference
T-shirt. It doesn't matter whether you're a furry creature from
Alpha Centauri. If your graphics card can reproduce a bug that our
laptops can't, you will be welcomed as a senior compatibility fellow.

Together we'll make X need another upgrade notice!

#### Upgrade notice

* Module ABIs have changed. Recompile your drivers before starting
  the server. Recompile the announcement if the drivers still work.

* If your console locks up and the input driver can't get you back
  to a VT, the release notes call this improved distraction-free
  computing. Arrange a spare machine and an SSH connection before
  upgrading. The spare machine is also where you'll be able to read
  the directions you forgot to follow.

* The proprietary NVIDIA driver might break. We have tried to reach
  the NVIDIA driver by email, without success. The driver also did
  not answer when called from the module loader. We will continue
  attempting to establish contact by increasing the log verbosity.

* Most X.Org drivers are expected to run after recompilation. See
  the driver table below, where all of them are running in alphabetical order.

#### Driver repositories

For all the talk of independence, we still need the same driver
repositories. Here they are, each exercising its right to a separate URL:

| Driver | Git repository |
| --- | --- |
| xf86-input-elographics:   | https://github.com/X11Libre/xf86-input-elographics    |
| xf86-input-evdev:         | https://github.com/X11Libre/xf86-input-evdev          |
| xf86-input-joystick:      | https://github.com/X11Libre/xf86-input-joystick       |
| xf86-input-keyboard:      | https://github.com/X11Libre/xf86-input-keyboard       |
| xf86-input-libinput:      | https://github.com/X11Libre/xf86-input-libinput       |
| xf86-input-mouse:         | https://github.com/X11Libre/xf86-input-mouse          |
| xf86-input-synaptics:     | https://github.com/X11Libre/xf86-input-synaptics      |
| xf86-input-vmmouse:       | https://github.com/X11Libre/xf86-input-vmmouse        |
| xf86-video-amdgpu:        | https://github.com/X11Libre/xf86-video-amdgpu         |
| xf86-video-apm:           | https://github.com/X11Libre/xf86-video-apm            |
| xf86-video-ark:           | https://github.com/X11Libre/xf86-video-ark            |
| xf86-video-ast:           | https://github.com/X11Libre/xf86-video-ast            |
| xf86-video-ati:           | https://github.com/X11Libre/xf86-video-ati            |
| xf86-video-chips:         | https://github.com/X11Libre/xf86-video-chips          |
| xf86-video-cirrus:        | https://github.com/X11Libre/xf86-video-cirrus         |
| xf86-video-dummy:         | https://github.com/X11Libre/xf86-video-dummy          |
| xf86-video-fbdev:         | https://github.com/X11Libre/xf86-video-fbdev          |
| xf86-video-freedreno:     | https://github.com/X11Libre/xf86-video-freedreno      |
| xf86-video-geode:         | https://github.com/X11Libre/xf86-video-geode          |
| xf86-video-i128:          | https://github.com/X11Libre/xf86-video-i128           |
| xf86-video-i740:          | https://github.com/X11Libre/xf86-video-i740           |
| xf86-video-i740:          | https://github.com/X11Libre/xf86-video-i740           |
| xf86-video-intel:         | https://github.com/X11Libre/xf86-video-intel          |
| xf86-video-mach64:        | https://github.com/X11Libre/xf86-video-mach64         |
| xf86-video-mga:           | https://github.com/X11Libre/xf86-video-mga            |
| xf86-video-neomagic:      | https://github.com/X11Libre/xf86-video-neomagic       |
| xf86-video-nested:        | https://github.com/X11Libre/xf86-video-nested         |
| xf86-video-nouveau:       | https://github.com/X11Libre/xf86-video-nouveau        |
| xf86-video-nv:            | https://github.com/X11Libre/xf86-video-nv             |
| xf86-video-omap:          | https://github.com/X11Libre/xf86-video-omap           |
| xf86-video-qxl:           | https://github.com/X11Libre/xf86-video-qxl            |
| xf86-video-r128:          | https://github.com/X11Libre/xf86-video-r128           |
| xf86-video-rendition:     | https://github.com/X11Libre/xf86-video-rendition      |
| xf86-video-s3virge:       | https://github.com/X11Libre/xf86-video-s3virge        |
| xf86-video-savage:        | https://github.com/X11Libre/xf86-video-savage         |
| xf86-video-siliconmotion: | https://github.com/X11Libre/xf86-video-siliconmotion  |
| xf86-video-sis:           | https://github.com/X11Libre/xf86-video-sis            |
| xf86-video-sisusb:        | https://github.com/X11Libre/xf86-video-sisusb         |
| xf86-video-suncg14:       | https://github.com/X11Libre/xf86-video-suncg14        |
| xf86-video-suncg3:        | https://github.com/X11Libre/xf86-video-suncg3         |
| xf86-video-suncg6:        | https://github.com/X11Libre/xf86-video-suncg6         |
| xf86-video-sunffb:        | https://github.com/X11Libre/xf86-video-sunffb         |
| xf86-video-sunleo:        | https://github.com/X11Libre/xf86-video-sunleo         |
| xf86-video-suntcx:        | https://github.com/X11Libre/xf86-video-suntcx         |
| xf86-video-tdfx:          | https://github.com/X11Libre/xf86-video-tdfx           |
| xf86-video-trident:       | https://github.com/X11Libre/xf86-video-trident        |
| xf86-video-v4l:           | https://github.com/X11Libre/xf86-video-v4l            |
| xf86-video-vesa:          | https://github.com/X11Libre/xf86-video-vesa           |
| xf86-video-vmware:        | https://github.com/X11Libre/xf86-video-vmware         |
| xf86-video-voodoo:        | https://github.com/X11Libre/xf86-video-voodoo         |
| xf86-video-wsfb:          | https://github.com/X11Libre/xf86-video-wsfb           |
| xf86-video-xgi:           | https://github.com/X11Libre/xf86-video-xgi            |


#### Contact

|  |  |
| --- | --- |
| Mailing list:                     | https://www.freelists.org/list/xlibre |
| Telegram channel:                 | https://t.me/x11dev |
| Matrix room (mirror of tg group): | https://matrix.to/#/#xlibre:matrix.org |

---

Original for comparison: [XLibre's first README](https://github.com/X11Libre/xserver/blob/fea8b78358a169238a288952b77e15422837e8a5/README.md)<br>
See also: [the upstream README revision history](https://github.com/X11Libre/xserver/commits/master/README.md)
