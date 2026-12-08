"""Exercise the actual small UI, including pause/reload/resume and hostile filenames."""
import os
from playwright.sync_api import sync_playwright, expect
from test_server import server, client, ACCESS, SECRET


def sign_in(page):
    page.get_by_label('Access key', exact=True).fill(ACCESS)
    page.get_by_label('Secret key', exact=True).fill(SECRET)
    page.get_by_role('button', name='Sign in', exact=True).click()
    expect(page.locator('#workspace')).to_be_visible()


def test_browser_upload_download_delete(server, client, tmp_path):
    with sync_playwright() as p:
        browser=p.chromium.launch(headless=True,args=['--no-sandbox'])
        context=browser.new_context(accept_downloads=True)
        page=context.new_page()
        errors=[]
        page.on('pageerror',lambda e:errors.append(str(e)))
        page.goto(server.url+'/_ui/');sign_in(page)
        page.get_by_role('link',name='test-bucket',exact=True).click()
        source=tmp_path/'<img onerror=alert(1)> café & file.bin'
        source.write_bytes(os.urandom(9*1024*1024))
        page.locator('#files').set_input_files(source)
        page.get_by_role('button',name='Upload',exact=True).click()
        expect(page.locator('#status')).to_have_text('Upload complete.',timeout=30000)
        link=page.get_by_role('link',name=source.name,exact=True)
        expect(link).to_be_visible()
        with page.expect_download() as download:
            link.click()
        assert open(download.value.path(),'rb').read()==source.read_bytes()
        assert page.locator('img').count()==0
        page.on('dialog',lambda d:d.accept())
        page.get_by_role('button',name='Delete',exact=True).click()
        expect(link).to_have_count(0)
        assert errors==[]
        browser.close()


def test_browser_pause_reload_resume(server, client, tmp_path):
    with sync_playwright() as p:
        browser=p.chromium.launch(headless=True,args=['--no-sandbox'])
        context=browser.new_context()
        page=context.new_page()
        source=tmp_path/'resume.bin';source.write_bytes(os.urandom(33*1024*1024))
        page.goto(server.url+'/_ui/#test-bucket/');sign_in(page)
        expect(page.locator('#uploadBox')).to_be_visible()
        # Let part 1 persist; simulate a network failure on all subsequent parts.
        def interrupt(route):
            if 'partNumber=' in route.request.url and 'partNumber=1' not in route.request.url:
                route.abort('internetdisconnected')
            else:
                route.continue_()
        page.route('**/*',interrupt)
        page.locator('#prefix').fill('archives/')
        page.locator('#files').set_input_files(source)
        page.get_by_role('button',name='Upload',exact=True).click()
        expect(page.locator("#progress")).to_have_js_property("value",8*1024*1024,timeout=30000)
        page.get_by_role('button',name='Pause',exact=True).click()
        expect(page.locator('#upload')).to_be_enabled(timeout=20000)
        expect(page.locator('#prefix')).to_have_value('archives/')
        uploads=client.list_multipart_uploads(Bucket='test-bucket')['Uploads']
        upload=uploads[0]['UploadId']
        assert client.list_parts(Bucket='test-bucket',Key='archives/resume.bin',UploadId=upload)['Parts'][0]['PartNumber']==1
        page.unroute('**/*')
        page.reload()
        expect(page.locator('#uploadBox')).to_be_visible()
        sent=[]
        page.on('request',lambda r:sent.append(r.url) if 'partNumber=' in r.url else None)
        page.locator('#prefix').fill('archives/')
        page.locator('#files').set_input_files(source)
        page.get_by_role('button',name='Upload',exact=True).click()
        expect(page.locator('#status')).to_have_text('Upload complete.',timeout=30000)
        assert not any('partNumber=1' in u for u in sent)
        assert client.get_object(Bucket='test-bucket',Key='archives/resume.bin')['Body'].read()==source.read_bytes()
        browser.close()


def test_presigned_active_content_cannot_access_ui(server,client):
    client.put_object(Bucket='test-bucket',Key='hostile.html',Body=b'<script>document.title="executed";fetch("/_ui/s3/")</script><p>untrusted</p>',ContentType='text/html')
    url=client.generate_presigned_url('get_object',Params={'Bucket':'test-bucket','Key':'hostile.html'})
    with sync_playwright() as p:
        browser=p.chromium.launch(headless=True,args=['--no-sandbox'])
        context=browser.new_context()
        page=context.new_page();page.goto(server.url+'/_ui/');sign_in(page)
        requests=[];page.on('request',lambda r:requests.append(r.url))
        page.goto(url)
        expect(page.get_by_text('untrusted')).to_be_visible()
        assert page.title()!='executed'
        assert not any('/_ui/' in u for u in requests)
        browser.close()


def test_browser_workspace_navigation_search_and_sort(server, client):
    for key, body in [('notes.txt', b'notes'), ('archive.zip', b'x' * 2048),
                      ('photos/summer/beach.jpg', b'photo')]:
        client.put_object(Bucket='test-bucket', Key=key, Body=body)
    with sync_playwright() as p:
        browser = p.chromium.launch(headless=True, args=['--no-sandbox'])
        page = browser.new_page()
        page.goto(server.url + '/_ui/');sign_in(page)
        page.get_by_role('link', name='test-bucket', exact=True).click()
        expect(page.locator('#list tr')).to_have_count(3)
        page.get_by_label('Sort items').select_option('size')
        expect(page.locator('#list .file-link')).to_have_text(['photos/', 'archive.zip', 'notes.txt'])
        page.get_by_label('Search this view').fill('NOTES')
        expect(page.locator('#list .file-link')).to_have_text(['notes.txt'])
        page.get_by_label('Search this view').fill('missing')
        expect(page.get_by_role('heading', name='No matches here.')).to_be_visible()
        page.get_by_role('button', name='Clear search').click()
        page.get_by_role('link', name='photos/', exact=True).click()
        page.get_by_role('link', name='summer/', exact=True).click()
        expect(page.locator('#prefix')).to_have_value('photos/summer/')
        expect(page.get_by_role('link', name='beach.jpg', exact=True)).to_be_visible()
        page.locator('#path').get_by_role('link', name='test-bucket', exact=True).click()
        expect(page.locator('#list tr')).to_have_count(3)
        page.locator('#path').get_by_role('link', name='All buckets', exact=True).click()
        page.get_by_role('button', name='New bucket', exact=True).click()
        expect(page.get_by_label('Bucket name', exact=True)).to_be_focused()
        page.get_by_label('Bucket name', exact=True).fill('weekend-projects')
        page.get_by_role('button', name='Create bucket', exact=True).click()
        expect(page.get_by_role('heading', name='weekend-projects', exact=True)).to_be_visible()
        expect(page.get_by_role('heading', name='Room for something good.')).to_be_visible()
        assert any(b['Name'] == 'weekend-projects' for b in client.list_buckets()['Buckets'])
        browser.close()


def test_browser_drop_mobile_and_listing_recovery(server, client):
    with sync_playwright() as p:
        browser = p.chromium.launch(headless=True, args=['--no-sandbox'])
        page = browser.new_page(viewport={'width': 390, 'height': 844})
        errors = []
        page.on('pageerror', lambda e: errors.append(str(e)))
        page.goto(server.url + '/_ui/#test-bucket/');sign_in(page)
        expect(page.locator('#uploadBox')).to_be_visible()
        transfer = page.evaluate_handle("""() => {
            const dt = new DataTransfer();
            dt.items.add(new File(['hello from a drop'], 'dropped.txt', {type: 'text/plain'}));
            dt.items.add(new File([], 'empty.txt', {type: 'text/plain'}));
            return dt;
        }""")
        page.locator('#dropzone').dispatch_event('drop', {'dataTransfer': transfer})
        expect(page.locator('#selectionTitle')).to_have_text('2 files ready to upload')
        page.get_by_role('button', name='Upload', exact=True).click()
        expect(page.locator('#status')).to_have_text('Upload complete.', timeout=30000)
        expect(page.locator('#list tr')).to_have_count(2)
        assert client.get_object(Bucket='test-bucket', Key='dropped.txt')['Body'].read() == b'hello from a drop'
        assert client.get_object(Bucket='test-bucket', Key='empty.txt')['ContentLength'] == 0
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
        page.route('**/_ui/s3/**', lambda route: route.fulfill(status=503, body='<Error><Message>Try again later</Message></Error>'))
        page.get_by_role('button', name='Refresh files').click()
        expect(page.get_by_role('heading', name='Something didn’t load.')).to_be_visible()
        page.unroute('**/_ui/s3/**')
        page.get_by_role('button', name='Try again', exact=True).click()
        expect(page.locator('#list tr')).to_have_count(2)
        assert errors == []
        browser.close()


def test_browser_search_pagination(server, client):
    # Search explicitly applies to loaded items and must not hide pagination.
    for i in range(201):
        client.put_object(Bucket='test-bucket', Key=f'file-{i:03}.txt', Body=b'x')
    with sync_playwright() as p:
        browser = p.chromium.launch(headless=True, args=['--no-sandbox'])
        page = browser.new_page()
        page.goto(server.url + '/_ui/#test-bucket/');sign_in(page)
        expect(page.locator('#list tr')).to_have_count(200)
        page.get_by_label('Search this view').fill('file-200')
        expect(page.get_by_role('heading', name='No matches here.')).to_be_visible()
        page.get_by_role('button', name='Load more', exact=True).click()
        expect(page.locator('#list .file-link')).to_have_text(['file-200.txt'])
        expect(page.locator('#listSummary')).to_have_text('1 matching of 201 loaded')
        browser.close()


def test_login_logout_and_session_expiry(server, client):
    with sync_playwright() as p:
        browser = p.chromium.launch(headless=True, args=['--no-sandbox'])
        page = browser.new_page(viewport={'width': 390, 'height': 844})
        page.goto(server.url + '/_ui/#test-bucket/')
        expect(page.get_by_role('heading', name='Welcome back.')).to_be_visible()
        expect(page.locator('#workspace')).to_be_hidden()
        expect(page.get_by_label('Access key', exact=True)).to_be_focused()
        page.get_by_label('Access key', exact=True).fill(ACCESS)
        page.get_by_label('Secret key', exact=True).fill('wrong')
        page.get_by_role('button', name='Show secret key').click()
        expect(page.locator('#secretKey')).to_have_attribute('type', 'text')
        page.get_by_role('button', name='Hide secret key').click()
        page.get_by_role('button', name='Sign in', exact=True).click()
        expect(page.locator('#loginError')).to_have_text('The access key or secret is incorrect.')
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
        sign_in(page)
        expect(page.get_by_role('heading', name='test-bucket', exact=True)).to_be_visible()
        assert page.evaluate('getComputedStyle(document.documentElement).colorScheme') == 'dark'
        assert 'pocket_session' not in page.evaluate('document.cookie')
        page.reload()
        expect(page.locator('#workspace')).to_be_visible()
        # Simulate expiry/revocation without reloading the open workspace.
        page.context.request.post(server.url + '/_ui/logout', headers={'X-Pocket-Request': '1'})
        page.get_by_role('button', name='Refresh files').click()
        expect(page.locator('#loginScreen')).to_be_visible()
        expect(page.locator('#loginError')).to_have_text('Your session ended. Sign in to continue.')
        sign_in(page)
        page.get_by_role('button', name='Sign out', exact=True).click()
        expect(page.locator('#workspace')).to_be_hidden()
        expect(page.locator('#secretKey')).to_have_value('')
        page.reload()
        expect(page.locator('#loginScreen')).to_be_visible()
        expect(page.locator('#signIn')).to_have_text('Sign in')
        browser.close()
