"""Playwright + Edge, no live API or platform access. --screenshots refreshes README assets."""
import sys
from pathlib import Path
from playwright.sync_api import sync_playwright
root=Path(__file__).resolve().parents[1]
base='http://127.0.0.1:8776'
source=root
html=(source/'web/index.html').read_text('utf8').replace("/*BOSS_CITY_CODES*/{}","{}").replace("/*GRADUATION_RULES*/",(source/'extension/graduation.js').read_text('utf8'))
capture="--screenshots" in sys.argv
def job(i,city,kw,status="pending"):
    return dict(id=i,city_code=city,city_name=city,keyword=kw,bucket=status,title='测试岗位 '+str(i),
                url='https://example.invalid/'+str(i),company='测试公司',area='深圳·南山区')
jobs=dict(ok=True,platform="boss",words=[],jobs=[
    job(1,"全国","AI后端开发"),job(2,"全国","AI后端开发"),job(3,"全国","产品"),
    job(4,"北京","AI后端开发"),job(5,"北京","产品"),job(6,"上海","Agent"),
    job(7,"上海","AI后端开发"),job(8,"厦门","产品"),job(9,"北京","产品","blocked"),
    job(10,"北京","产品","delivered"),job(11,"全国","AI后端开发","held")
])
cfg={'platform':'boss','cities':['100010000'],'keywords':'AI'}
with sync_playwright() as pw:
    b=pw.chromium.launch(channel='msedge',headless=True)
    pg=b.new_page(viewport={'width':1440,'height':960},service_workers='block')
    pg.set_default_timeout(4000)
    errs=[]
    pg.on('pageerror',lambda e:errs.append(str(e)))
    def handler(route):
        req=route.request
        if req.url==base+'/':return route.fulfill(body=html,content_type='text/html; charset=utf-8')
        if req.url==base+'/api/config':
            if req.method=='POST':
                cfg.update(req.post_data_json)
                return route.fulfill(json={'ok':True})
            return route.fulfill(json=cfg)
        if req.url.startswith(base+'/api/pending-jobs?'):return route.fulfill(json=jobs)
        if req.url.startswith(base+'/api/status'):
            return route.fulfill(json=dict(connected=False,logs=[],status=dict(phase="idle",
                delivered_today=0,daily_limit=10,delivered_total=1,queue_total=8,platform_tasks=[],
                city_progress=[],paused=False,running=False)))
        return route.abort()
    pg.route('**/*',handler)
    pg.goto(base)
    pg.wait_for_function("document.querySelector('#yearTip').textContent.length>0")
    def open_pending():
        pg.click('#tabPending')
        pg.wait_for_selector('.pick',state='attached')
    def chosen():
        return pg.evaluate('selectedIds()')
    def ids():
        return pg.evaluate('shown.map(j=>j.id)')
    if capture:
        (root/'assets').mkdir(exist_ok=True)
        pg.wait_for_timeout(450)
        pg.screenshot(path=str(root/'assets/console.png'),animations="disabled")
    open_pending()
    if capture:
        pg.wait_for_timeout(450)
        pg.screenshot(path=str(root/'assets/queue.png'),animations="disabled")
    group=pg.locator('#pendingContainer .city-card').first
    toggle=group.locator('.group-toggle')
    select=group.locator('.group-pick')
    assert toggle.get_attribute('aria-expanded')=='true'
    assert pg.locator('.group-pick').count()==7
    pg.locator('.pick[value="3"]').check()
    group.locator('.pick').first.check()
    assert select.evaluate('e=>e.indeterminate')
    select.click()
    assert chosen()==[1,2,3] and select.is_checked()
    toggle.click()
    assert not group.locator('.job-list').is_visible() and chosen()==[1,2,3]
    assert '已选 2 / 2' in group.inner_text()
    dialogs=[]
    def cancel(d):
        dialogs.append(d.message)
        d.dismiss()
    pg.on('dialog',cancel)
    pg.click('#sendSome')
    assert '含折叠组内 2 个' in dialogs[-1]
    select.uncheck()
    assert chosen()==[3]
    pg.click('#bucket')
    pg.click('#bucketPicker button[value="held"]')
    assert toggle.get_attribute('aria-expanded')=='true'
    pg.click('#bucket')
    pg.click('#bucketPicker button[value="pending"]')
    assert toggle.get_attribute('aria-expanded')=='false'
    pg.reload()
    open_pending()
    assert toggle.get_attribute('aria-expanded')=='false' and chosen()==[]
    toggle.click()
    pg.reload()
    open_pending()
    assert toggle.get_attribute('aria-expanded')=='true'
    pg.fill('#filterSearch','测试岗位 2')
    select.check()
    assert chosen()==[2]
    pg.fill('#filterSearch','')
    assert chosen()==[]
    pg.click('#filterCity')
    assert pg.locator('#filterChoices label').all_text_contents()==['全国','北京','上海','厦门']
    def option(name):
        return pg.locator('#filterChoices label').filter(has_text=name).locator('input')
    option('北京').check()
    option('上海').check()
    assert ids()==[4,5,6,7]
    pg.click('#doneFilter')
    pg.click('#filterKeyword')
    option('产品').check()
    pg.fill('#filterLookup','AI')
    option('AI后端开发').check()
    pg.keyboard.press('Escape')
    assert ids()==[4,5,7]
    pg.click('button:text-is("全选筛选结果")')
    assert chosen()==[4,5,7]
    pg.click('#filterCity')
    pg.click('#resetFilter')
    assert ids()==[1,2,3,4,5,7,8] and chosen()==[]
    pg.click('#filterKeyword')
    pg.click('#resetFilter')
    assert len(ids())==8
    pg.click('#bucket')
    pg.click('#bucketPicker button[value="blocked"]')
    assert pg.locator('.group-pick').count()==0
    pg.click('#bucket')
    pg.click('#bucketPicker button[value="contacted"]')
    assert pg.locator('.group-pick').count()==0
    pg.click('#bucket')
    pg.click('#bucketPicker button[value="pending"]')
    jobs['jobs']=jobs['jobs'][:3]
    pg.click('button:text-is("刷新列表")')
    pg.wait_for_function("!loadingList && shown.length===3")
    pg.click('#filterCity')
    assert pg.locator('#filterChoices label').all_text_contents()==['全国']
    pg.click('#doneFilter')
    pg.locator('.pick').first.check()

    assert not errs,errs
    print("Verified per-group selection, collapsed state, restore on reload, folded count, multi-city and keyword intersection, nationwide-only scope, read-only groups.")
    b.close()
