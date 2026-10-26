"""Exercise the actual small UI, including pause/reload/resume and hostile filenames."""
import os
from playwright.sync_api import sync_playwright, expect
from test_server import server, client, ACCESS, SECRET


def test_browser_upload_download_delete(server, client, tmp_path):
    with sync_playwright() as p:
        browser=p.chromium.launch(headless=True,args=['--no-sandbox'])
        context=browser.new_context(http_credentials={'username':ACCESS,'password':SECRET},accept_downloads=True)
        page=context.new_page()
        errors=[]
        page.on('pageerror',lambda e:errors.append(str(e)))
        page.goto(server.url+'/_ui/')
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
        context=browser.new_context(http_credentials={'username':ACCESS,'password':SECRET})
        page=context.new_page()
        source=tmp_path/'resume.bin';source.write_bytes(os.urandom(33*1024*1024))
        page.goto(server.url+'/_ui/#test-bucket/')
        expect(page.locator('#uploadBox')).to_be_visible()
        # Let part 1 persist; simulate a network failure on all subsequent parts.
        def interrupt(route):
            if 'partNumber=' in route.request.url and 'partNumber=1' not in route.request.url:
                route.abort('internetdisconnected')
            else:
                route.continue_()
        page.route('**/*',interrupt)
        page.locator('#files').set_input_files(source)
        page.get_by_role('button',name='Upload',exact=True).click()
        expect(page.locator("#progress")).to_have_js_property("value",8*1024*1024,timeout=30000)
        page.get_by_role('button',name='Pause',exact=True).click()
        expect(page.locator('#upload')).to_be_enabled(timeout=20000)
        uploads=client.list_multipart_uploads(Bucket='test-bucket')['Uploads']
        upload=uploads[0]['UploadId']
        assert client.list_parts(Bucket='test-bucket',Key='resume.bin',UploadId=upload)['Parts'][0]['PartNumber']==1
        page.unroute('**/*')
        page.reload()
        expect(page.locator('#uploadBox')).to_be_visible()
        sent=[]
        page.on('request',lambda r:sent.append(r.url) if 'partNumber=' in r.url else None)
        page.locator('#files').set_input_files(source)
        page.get_by_role('button',name='Upload',exact=True).click()
        expect(page.locator('#status')).to_have_text('Upload complete.',timeout=30000)
        assert not any('partNumber=1' in u for u in sent)
        assert client.get_object(Bucket='test-bucket',Key='resume.bin')['Body'].read()==source.read_bytes()
        browser.close()


def test_presigned_active_content_cannot_access_ui(server,client):
    client.put_object(Bucket='test-bucket',Key='hostile.html',Body=b'<script>document.title="executed";fetch("/_ui/s3/")</script><p>untrusted</p>',ContentType='text/html')
    url=client.generate_presigned_url('get_object',Params={'Bucket':'test-bucket','Key':'hostile.html'})
    with sync_playwright() as p:
        browser=p.chromium.launch(headless=True,args=['--no-sandbox'])
        context=browser.new_context(http_credentials={'username':ACCESS,'password':SECRET})
        page=context.new_page();page.goto(server.url+'/_ui/')
        requests=[];page.on('request',lambda r:requests.append(r.url))
        page.goto(url)
        expect(page.get_by_text('untrusted')).to_be_visible()
        assert page.title()!='executed'
        assert not any('/_ui/' in u for u in requests)
        browser.close()
