# The sitecustomize of the Python service. Python has no variables for these addresses, so
# requests to them go to the address in the variable that the other versions read. Everything
# else that is not a fake is refused.
import importlib.abc
import importlib.util
import os
import sys
from urllib.parse import urlsplit

_HEROES = 'https://cdn.cloudflare.steamstatic.com/apps/dota2/images/dota_react/heroes/'
_TARGETS = (
    ('https://gql.twitch.tv/gql', 'TWITCH_GQL_URL'),
    ('https://usher.ttvnw.net', 'TWITCH_USHER_URL'),
    ('https://www.dota2.com/datafeed/herolist?language=english', 'HERO_LIST_URL'),
    (
        'https://raw.githubusercontent.com/odota/dotaconstants/master/build/heroes.json',
        'HERO_LIST_FALLBACK_URL',
    ),
    (
        'https://stats.spectral.gg/lrg2/api/?mod=metadata&gets=heroes&legacyh',
        'HERO_LIST_LEGACY_URL',
    ),
    (
        'https://raw.githubusercontent.com/odota/dotaconstants/refs/heads/master/build/'
        'hero_abilities.json',
        'HERO_ABILITIES_URL',
    ),
    (_HEROES, 'HERO_IMAGE_URL'),
    ('https://courier.spectral.gg/images/dota/portraits_lg/', 'HERO_PORTRAIT_URL'),
)


def _redirect(address):
    for start, variable in _TARGETS:
        target = os.environ.get(variable)
        if target and address.startswith(start):
            return target + address[len(start):]
    host = urlsplit(address).hostname
    if host == 'fakes':
        return address
    # The network has no way out either. This makes the attempt visible.
    print(f'Refused a connection to {host}', file=sys.stderr, flush=True)
    raise ConnectionError(f'Refused a connection to {host}')


def _patch(adapters):
    send = adapters.HTTPAdapter.send

    def redirected(self, request, *args, **kwargs):
        request.url = _redirect(request.url)
        return send(self, request, *args, **kwargs)

    adapters.HTTPAdapter.send = redirected


class _Hook(importlib.abc.MetaPathFinder):
    """Patches requests when the service imports it, so the preload loads nothing by itself."""

    def find_spec(self, name, path, target=None):
        if name != 'requests.adapters':
            return None
        sys.meta_path.remove(self)
        spec = importlib.util.find_spec(name)
        run = spec.loader.exec_module

        def exec_module(module):
            run(module)
            _patch(module)

        spec.loader.exec_module = exec_module
        return spec


sys.meta_path.insert(0, _Hook())
