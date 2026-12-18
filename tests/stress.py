"""30 static application runs, two concurrent sessions and a rejection."""
import os
import subprocess
import tempfile
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

root = Path(__file__).resolve().parents[1]
binary = root / 'target/debug/appbox'

with tempfile.TemporaryDirectory() as directory:
    base = Path(directory)
    env = dict(os.environ, XDG_STATE_HOME=directory)
    state = base / 'appbox'

    def cli(*args):
        return subprocess.check_output([binary, *args], env=env, text=True, timeout=45).strip()

    def launch(index):
        path = base / f'project{index}'
        path.mkdir(exist_ok=True)
        source = (root / 'examples/counter/index.html').read_text()
        (path / 'index.html').write_text(source.replace('Clicks:', f'P{index}:'))
        return cli('start', path.name, path)

    def exercise(session):
        try:
            initial = base / (session + '.png')
            clicked = base / (session + '-clicked.png')
            cli('screenshot',session,initial)
            cli('click',session,'100','80')
            cli('screenshot',session,clicked)
            assert initial.read_bytes() != clicked.read_bytes()
        finally:
            cli('stop',session)
        assert not (state / session).exists()

    def allocated():
        return sum(p.stat().st_blocks * 512 for p in state.rglob('*'))

    cli('storage')
    before = allocated()
    with ThreadPoolExecutor(2) as pool:
        for lap in range(3):
            for start in range(0,10,2):
                sessions = list(pool.map(launch,[start,start+1]))
                if start == 0 and lap == 0:
                    try:
                        launch(11)
                        raise AssertionError('expected capacity rejection')
                    except subprocess.CalledProcessError:
                        assert len(cli('list').splitlines()) == 3
                list(pool.map(exercise,sessions))
                assert not list(state.glob('local-*'))
            print('pass',lap+1,'retained bytes',allocated()-before,flush=True)
    for folder in (state / 'recordings').iterdir():
        for path in [*folder.iterdir(),folder]:
            os.utime(path,(1,1))
    print(cli('clean','--apply').splitlines()[-1])
    assert not list((state/'recordings').iterdir())
    print('bytes after expiry',allocated()-before)
